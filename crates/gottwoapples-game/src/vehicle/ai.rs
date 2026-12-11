//! Copy -> live autonomous AI handoff for vehicles (`copy_to_live_ai`),
//! implementing Recipe 1 of `docs/research/mp2/s4-aircraft-anim-ai.md` Part C
//! and fixing all 7 bugs audited in §C.2.
//!
//! Callers MUST release any ambient population hold (`caps -> 1.0`,
//! `budget -> saved`) **before** calling [`copy_to_live_ai`] so GTA's ambient
//! culler does not immediately reap the newly demoted `POPTYPE_RANDOM_WANDER`
//! vehicle (S4 §C.5).

use crate::entity::{GameThread, ScriptHandle, get_script_handle, read_velocity_with_handle};
use crate::mem::{PoolSlab, USER_MIN_ADDR, veh_read};
use crate::rva::RvaTable;
use crate::vehicle::apply::write_neutral_car_inputs;
use crate::vehicle::math::vec3_len;
use crate::vehicle::read::read_vehicle_seats;
use crate::vehicle::spawn::{call_damage_proof, read_entity_pop, write_entity_pop};
use crate::vehicle::{
    POPTYPE_RANDOM_WANDER, RVA_CLEAR_PED_TASKS, RVA_GET_VEH_SEAT_MGR, RVA_PED_SET_MISSION_OWNER,
    RVA_SET_BLOCKING_OF_NON_TEMPORARY_EVENTS_H, RVA_SET_PED_AS_NO_LONGER_NEEDED_H,
    RVA_SET_PED_INTO_VEHICLE_DIRECT, RVA_SET_PED_KEEP_TASK, RVA_SET_VEHICLE_AS_NO_LONGER_NEEDED_H,
    RVA_TASK_VEHICLE_DRIVE_WANDER, RVA_VEH_KEEP_ENGINE_ON_ABANDONED_H, RVA_VEH_PARKED_COMP,
    RVA_VEH_SET_ENGINE_ON_H, RVA_VEH_SET_HANDBRAKE_H, RVA_VEH_SET_LOCK_FLAG, VehicleClass,
    classify, ecs_comp, resolve_rva,
};

/// Standard GTA normal traffic driving style (`0xC00AB` = `786_603`: obey lanes,
/// stop at traffic lights, avoid obstacles).
pub const AI_DRIVING_STYLE_NORMAL: i32 = 786_603;
/// Minimum AI wander target speed (m/s).
pub const AI_WANDER_MIN_SPEED_MPS: f32 = 10.0;
/// Maximum AI wander target speed (m/s).
pub const AI_WANDER_MAX_SPEED_MPS: f32 = 22.0;
/// Speed threshold (m/s) below which a driverless copy is treated as parked.
pub const PARKED_SPEED_THRESHOLD_MPS: f32 = 0.5;

/// Options passed to [`copy_to_live_ai`].
#[derive(Clone, Copy, Debug, Default)]
pub struct CopyToAiOptions {
    /// Whether `carinput` (`veh_ci_store`) was driving this vehicle copy.
    pub was_carinput_active: bool,
    /// Optional explicit driver ped pointer (e.g. a freshly spawned resident
    /// ambient driver to seat into a moving driverless copy before wandering).
    pub driver_ped: Option<u64>,
    /// Local player's current vehicle pointer (never handed off to AI).
    pub local_current_vehicle: Option<u64>,
    /// Explicit parked hint (e.g. from network `tflag::PARKED`).
    pub parked_hint: bool,
}

/// Pure decision produced by [`plan_ai_handoff`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AiHandoffPlan {
    /// Entity is not live or is the local player's current vehicle.
    Skip,
    /// Non-road vehicle (`Plane`, `Heli`, `Boat`, `Other`): release overrides &
    /// demote pop, NEVER issue `TASK_VEHICLE_DRIVE_WANDER`.
    NonRoadRelease { class: VehicleClass },
    /// Parked road vehicle with no driver: leave engine off, leave parked.
    Parked,
    /// Moving road vehicle with no live driver yet: caller should spawn/supply
    /// a resident ambient driver ped and re-invoke `copy_to_live_ai`.
    NeedsDriver { speed_mps: f32 },
    /// Road vehicle with a live driver ready for `TASK_VEHICLE_DRIVE_WANDER`.
    DriveWander {
        driver: u64,
        needs_seat_warp: bool,
        cruise_speed_mps: f32,
    },
}

/// Pure branching logic for S4 Part C Recipe 1 (unit-tested outside the game).
pub fn plan_ai_handoff(
    live: bool,
    is_local_vehicle: bool,
    class: VehicleClass,
    parked: bool,
    speed_mps: f32,
    seated_driver: Option<u64>,
    supplied_driver: Option<u64>,
) -> AiHandoffPlan {
    if !live || is_local_vehicle {
        return AiHandoffPlan::Skip;
    }
    if !class.is_road_or_bike() {
        return AiHandoffPlan::NonRoadRelease { class };
    }
    let speed = if speed_mps.is_finite() && speed_mps > 0.0 {
        speed_mps
    } else {
        0.0
    };
    if let Some(drv) = seated_driver {
        if parked && speed < PARKED_SPEED_THRESHOLD_MPS {
            return AiHandoffPlan::Parked;
        }
        return AiHandoffPlan::DriveWander {
            driver: drv,
            needs_seat_warp: false,
            cruise_speed_mps: speed.clamp(AI_WANDER_MIN_SPEED_MPS, AI_WANDER_MAX_SPEED_MPS),
        };
    }
    if parked || speed < PARKED_SPEED_THRESHOLD_MPS {
        return AiHandoffPlan::Parked;
    }
    if let Some(drv) = supplied_driver {
        return AiHandoffPlan::DriveWander {
            driver: drv,
            needs_seat_warp: true,
            cruise_speed_mps: speed.clamp(AI_WANDER_MIN_SPEED_MPS, AI_WANDER_MAX_SPEED_MPS),
        };
    }
    AiHandoffPlan::NeedsDriver { speed_mps: speed }
}

/// Outcome returned by [`copy_to_live_ai`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AiHandoffResult {
    /// Vehicle was dead or is the local player's vehicle — untouched.
    Skipped,
    /// Non-road vehicle (`Plane`/`Heli`/`Boat`/`Other`): overrides cleared and
    /// pop demoted; `TASK_VEHICLE_DRIVE_WANDER` intentionally NOT issued.
    NonRoadReleased { class: VehicleClass },
    /// Parked road vehicle demoted to ambient (`POPTYPE_RANDOM_WANDER`) with engine off.
    HandedOffParked,
    /// Moving road vehicle had no live driver ped; overrides cleared and pop
    /// demoted, caller may spawn a resident ambient driver and call again.
    NeedsDriverPed { speed_mps: f32 },
    /// Road vehicle handed off to autonomous AI driving (`TASK_VEHICLE_DRIVE_WANDER`).
    HandedOffDriving {
        driver: u64,
        cruise_speed_mps: f32,
        wander_issued: bool,
    },
}

/// Resolves the universal internal driver seat index (`get_veh_seat_mgr(id) + 0x40`,
/// fallback `0`) matching `src/hook.rs:16840`.
pub fn resolve_driver_seat_idx(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
) -> i32 {
    let fn_sm = resolve_rva(rvas, "get_veh_seat_mgr", RVA_GET_VEH_SEAT_MGR);
    if let Some(sm) = ecs_comp(gt, base, rvas, fn_sm, veh_slab, veh)
        && rvas.veh_seat_list_off != 0
    {
        let list = sm + rvas.veh_seat_list_off;
        if let Some(ds) = veh_read::<i8>(list as usize) {
            let seat_count = veh_read::<i8>((list + 2) as usize)
                .filter(|&last| last >= 0)
                .map_or(16u8, |last| (last as u8).min(15) + 1);
            return i32::from(crate::vehicle::read::sanitize_driver_seat_raw(
                ds, seat_count,
            ));
        }
    }
    0
}

/// Hands a vehicle copy (and its driver ped, if present) over to GTA VI's live
/// autonomous AI without despawning (S4 Part C Recipe 1):
///
/// 1. Validates liveness, excludes local player vehicle, checks [`classify`].
/// 2. Releases `carinput` overrides (`veh_ci_store` neutral), clears
///    `veh_keep_engine_on_abandoned_h(0)`, clears damage proofs, and demotes
///    population bits (`6/7 -> 5` `POPTYPE_RANDOM_WANDER`) + optional
///    `SET_VEHICLE_AS_NO_LONGER_NEEDED`.
/// 3. For non-road vehicles (`Plane`/`Heli`/`Boat`/`Other`), stops here (never
///    issues road `TASK_VEHICLE_DRIVE_WANDER`).
/// 4. For parked road cars, leaves engine off and returns `HandedOffParked`.
/// 5. For moving/driven road cars, restores driver ped AI (`pop -> 5`,
///    `ped_set_mission_owner(0)`, `call_damage_proof(false)`,
///    `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS(0)`, `SET_PED_KEEP_TASK(0)`,
///    `CLEAR_PED_TASKS`), ensures engine ON (`disable_autostart = 0`) & handbrake
///    OFF, and issues `TASK_VEHICLE_DRIVE_WANDER` (`786_603`).
#[allow(clippy::too_many_arguments)]
pub fn copy_to_live_ai(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    ped_slab: Option<&PoolSlab>,
    copy: u64,
    opts: &CopyToAiOptions,
) -> AiHandoffResult {
    let copy_u = copy as usize;
    let live = copy_u >= USER_MIN_ADDR
        && veh_slab.map_or(true, |s| s.slot_if_live(copy_u, None).is_some());
    let is_local = opts.local_current_vehicle == Some(copy);
    if !live || is_local {
        return AiHandoffResult::Skipped;
    }

    let class = classify(copy, veh_slab, rvas);
    let vh = get_script_handle(gt, base, rvas, copy);

    // Step 2: Release network driving overrides on the vehicle.
    if opts.was_carinput_active && class.is_road_or_bike() {
        let _ = write_neutral_car_inputs(gt, base, rvas, veh_slab, copy, false);
    }
    if let Some(h) = vh {
        let fn_keep = resolve_rva(
            rvas,
            "veh_keep_engine_on_abandoned_h",
            RVA_VEH_KEEP_ENGINE_ON_ABANDONED_H,
        );
        if base != 0 && fn_keep != 0 {
            let f: extern "system" fn(*const ScriptHandle, u8) =
                unsafe { core::mem::transmute((base + fn_keep) as usize) };
            f(&h, 0);
        }
    }
    let _ = call_damage_proof(gt, base, rvas, veh_slab, copy, false);

    // Step 3: Demote population bits (`6`/`7` -> `5` POPTYPE_RANDOM_WANDER) + optional no-longer-needed.
    if read_entity_pop(copy, veh_slab, rvas).is_none_or(|(p, _)| p == 6 || p == 7) {
        let _ = write_entity_pop(copy, veh_slab, rvas, POPTYPE_RANDOM_WANDER);
    }
    if let Some(mut h) = vh {
        let fn_nln = resolve_rva(
            rvas,
            "set_vehicle_as_no_longer_needed_h",
            RVA_SET_VEHICLE_AS_NO_LONGER_NEEDED_H,
        );
        if base != 0 && fn_nln != 0 {
            // SAFETY: 16-byte-aligned `&mut ScriptHandle`; gated to `0` until Test C3.
            let f: extern "system" fn(*mut ScriptHandle) =
                unsafe { core::mem::transmute((base + fn_nln) as usize) };
            f(&mut h);
        }
    }

    // Read parked state, live speed, and seated driver.
    let parked_comp = ecs_comp(
        gt,
        base,
        rvas,
        resolve_rva(rvas, "veh_parked_comp", RVA_VEH_PARKED_COMP),
        veh_slab,
        copy,
    )
    .and_then(|c| veh_read::<u32>((c + rvas.veh_parked_comp_flags_off) as usize))
    .is_some_and(|fl| (fl & 0xA) != 0);
    let parked = opts.parked_hint || parked_comp;

    let speed_mps = vh
        .and_then(|h| read_velocity_with_handle(gt, base, rvas, h))
        .map_or(0.0, vec3_len);

    let seats = read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, copy);
    let seated_driver = seats.driver.filter(|&d| {
        (d as usize) >= USER_MIN_ADDR
            && ped_slab.map_or(true, |s| s.slot_if_live(d as usize, None).is_some())
    });
    let supplied_driver = opts.driver_ped.filter(|&d| {
        (d as usize) >= USER_MIN_ADDR
            && ped_slab.map_or(true, |s| s.slot_if_live(d as usize, None).is_some())
    });

    match plan_ai_handoff(
        live,
        is_local,
        class,
        parked,
        speed_mps,
        seated_driver,
        supplied_driver,
    ) {
        AiHandoffPlan::Skip => AiHandoffResult::Skipped,
        AiHandoffPlan::NonRoadRelease { class } => AiHandoffResult::NonRoadReleased { class },
        AiHandoffPlan::Parked => AiHandoffResult::HandedOffParked,
        AiHandoffPlan::NeedsDriver { speed_mps } => AiHandoffResult::NeedsDriverPed { speed_mps },
        AiHandoffPlan::DriveWander {
            driver,
            needs_seat_warp,
            cruise_speed_mps,
        } => {
            // If caller supplied a fresh unseated driver ped, unlock doors and warp into driver seat.
            if needs_seat_warp {
                if let Some(h) = vh {
                    let fn_unlock = resolve_rva(rvas, "veh_set_lock_flag", RVA_VEH_SET_LOCK_FLAG);
                    if base != 0 && fn_unlock != 0 {
                        let unlock: extern "system" fn(*const ScriptHandle, u32) =
                            unsafe { core::mem::transmute((base + fn_unlock) as usize) };
                        unlock(&h, 1);
                    }
                }
                let fn_into = resolve_rva(
                    rvas,
                    "set_ped_into_vehicle_direct",
                    RVA_SET_PED_INTO_VEHICLE_DIRECT,
                );
                if base != 0 && fn_into != 0 {
                    let drv_seat = resolve_driver_seat_idx(gt, base, rvas, veh_slab, copy);
                    // SAFETY: verified 4-arg `SET_PED_INTO_VEHICLE_DIRECT(CPed*, CVehicle*, 0, seat)`.
                    let set_into: extern "system" fn(u64, u64, u8, i32) =
                        unsafe { core::mem::transmute((base + fn_into) as usize) };
                    set_into(driver, copy, 0, drv_seat);
                }
            }

            // Step 4: Full Ped AI Restoration on the driver ped (fixes S4 C.2 Bugs #1, #2, #3, #5).
            if read_entity_pop(driver, ped_slab, rvas).is_none_or(|(p, _)| p == 6 || p == 7) {
                let _ = write_entity_pop(driver, ped_slab, rvas, POPTYPE_RANDOM_WANDER);
            }
            let fn_owner = resolve_rva(rvas, "ped_set_mission_owner", RVA_PED_SET_MISSION_OWNER);
            if base != 0 && fn_owner != 0 {
                // SAFETY: verified `(CPed*, u32 owner)` (`0x00CDD5B0`); `0` clears mission ownership (Test C3).
                let set_owner: extern "system" fn(u64, u32) =
                    unsafe { core::mem::transmute((base + fn_owner) as usize) };
                set_owner(driver, 0);
            }
            let _ = call_damage_proof(gt, base, rvas, ped_slab, driver, false);

            let dh = get_script_handle(gt, base, rvas, driver);
            if let Some(h) = dh {
                let fn_block = resolve_rva(
                    rvas,
                    "set_blocking_of_non_temporary_events_h",
                    RVA_SET_BLOCKING_OF_NON_TEMPORARY_EVENTS_H,
                );
                if base != 0 && fn_block != 0 {
                    let f: extern "system" fn(*const ScriptHandle, u8) =
                        unsafe { core::mem::transmute((base + fn_block) as usize) };
                    f(&h, 0);
                }
            }
            // CRITICAL S4 C.2 Bug #1 fix: clear `SET_PED_KEEP_TASK(driver, 0)`!
            let fn_keep_task = resolve_rva(rvas, "set_ped_keep_task", RVA_SET_PED_KEEP_TASK);
            if base != 0 && fn_keep_task != 0 {
                let f: extern "system" fn(u64, u8) =
                    unsafe { core::mem::transmute((base + fn_keep_task) as usize) };
                f(driver, 0);
            }
            if let Some(mut h) = dh {
                let fn_clear = resolve_rva(rvas, "clear_ped_tasks", RVA_CLEAR_PED_TASKS);
                if base != 0 && fn_clear != 0 {
                    let f: extern "system" fn(*const ScriptHandle) =
                        unsafe { core::mem::transmute((base + fn_clear) as usize) };
                    f(&h);
                }
                let fn_ped_nln = resolve_rva(
                    rvas,
                    "set_ped_as_no_longer_needed_h",
                    RVA_SET_PED_AS_NO_LONGER_NEEDED_H,
                );
                if base != 0 && fn_ped_nln != 0 {
                    // SAFETY: 16-byte-aligned `&mut ScriptHandle`; gated to `0` until Test C3.
                    let f: extern "system" fn(*mut ScriptHandle) =
                        unsafe { core::mem::transmute((base + fn_ped_nln) as usize) };
                    f(&mut h);
                }
            }

            // Ensure vehicle engine ON (with normal autostart `0`) and handbrake OFF.
            if let Some(h) = vh {
                let fn_eng = resolve_rva(rvas, "veh_set_engine_on_h", RVA_VEH_SET_ENGINE_ON_H);
                if base != 0 && fn_eng != 0 {
                    let f: extern "system" fn(*const ScriptHandle, u8, u8, u8) =
                        unsafe { core::mem::transmute((base + fn_eng) as usize) };
                    f(&h, 1, 1, 0);
                }
                let fn_hb = resolve_rva(rvas, "veh_set_handbrake_h", RVA_VEH_SET_HANDBRAKE_H);
                if base != 0 && fn_hb != 0 {
                    let f: extern "system" fn(*const ScriptHandle, u8) =
                        unsafe { core::mem::transmute((base + fn_hb) as usize) };
                    f(&h, 0);
                }
            }

            // Issue `TASK_VEHICLE_DRIVE_WANDER(&dh, &vh, cruise_speed, 0.0, 786_603)`.
            let mut wander_issued = false;
            let fn_wander = resolve_rva(
                rvas,
                "task_vehicle_drive_wander",
                RVA_TASK_VEHICLE_DRIVE_WANDER,
            );
            if base != 0
                && fn_wander != 0
                && let (Some(dh), Some(vh)) = (get_script_handle(gt, base, rvas, driver), vh)
            {
                let wander: extern "system" fn(
                    *const ScriptHandle,
                    *const ScriptHandle,
                    f32,
                    f32,
                    i32,
                ) = unsafe { core::mem::transmute((base + fn_wander) as usize) };
                wander(&dh, &vh, cruise_speed_mps, 0.0, AI_DRIVING_STYLE_NORMAL);
                wander_issued = true;
            }

            AiHandoffResult::HandedOffDriving {
                driver,
                cruise_speed_mps,
                wander_issued,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_handoff_plan_never_issues_road_wander_on_aircraft_or_boats() {
        for cls in [
            VehicleClass::Plane,
            VehicleClass::Heli,
            VehicleClass::Boat,
            VehicleClass::Other,
        ] {
            assert_eq!(
                plan_ai_handoff(true, false, cls, false, 40.0, Some(0x1234_0000), None),
                AiHandoffPlan::NonRoadRelease { class: cls }
            );
        }
    }

    #[test]
    fn ai_handoff_plan_branches_parked_moving_driverless_and_supplied() {
        // Dead or local player vehicle -> Skip
        assert_eq!(
            plan_ai_handoff(false, false, VehicleClass::Road, false, 15.0, Some(0x10000), None),
            AiHandoffPlan::Skip
        );
        assert_eq!(
            plan_ai_handoff(true, true, VehicleClass::Road, false, 15.0, Some(0x10000), None),
            AiHandoffPlan::Skip
        );

        // Parked with no driver -> Parked
        assert_eq!(
            plan_ai_handoff(true, false, VehicleClass::Road, true, 0.0, None, None),
            AiHandoffPlan::Parked
        );
        // Stationary driverless -> Parked
        assert_eq!(
            plan_ai_handoff(true, false, VehicleClass::Road, false, 0.2, None, None),
            AiHandoffPlan::Parked
        );

        // Moving driverless without supplied driver -> NeedsDriver
        assert_eq!(
            plan_ai_handoff(true, false, VehicleClass::Road, false, 14.0, None, None),
            AiHandoffPlan::NeedsDriver { speed_mps: 14.0 }
        );

        // Moving driverless WITH supplied driver -> DriveWander + needs_seat_warp = true
        assert_eq!(
            plan_ai_handoff(
                true,
                false,
                VehicleClass::Road,
                false,
                14.0,
                None,
                Some(0x2000_0000)
            ),
            AiHandoffPlan::DriveWander {
                driver: 0x2000_0000,
                needs_seat_warp: true,
                cruise_speed_mps: 14.0
            }
        );

        // Seated driver at highway speed -> clamps cruise speed to [10, 22] m/s
        assert_eq!(
            plan_ai_handoff(
                true,
                false,
                VehicleClass::Bike,
                false,
                45.0,
                Some(0x3000_0000),
                None
            ),
            AiHandoffPlan::DriveWander {
                driver: 0x3000_0000,
                needs_seat_warp: false,
                cruise_speed_mps: 22.0
            }
        );
    }
}
