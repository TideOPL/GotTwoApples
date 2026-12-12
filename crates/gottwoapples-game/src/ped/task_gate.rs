// SPDX-License-Identifier: GPL-3.0-or-later
// Portions ported from sixm (https://github.com/traidy2222/sixm, mods/sixm/src/ped_task_gate.rs @ 1be8424), GPL-3.0-or-later, sixm contributors.
//! Fail-closed ped task readiness gate (`can_take_task`).
//!
//! Issuing a task to a ped that is absent, dead/dying, ragdolling, falling, or getting up is
//! refused by the title and causes its task helper to fault reading the ped back
//! (`game_scarlett_master.exe + 0x013B42CF`).
//!
//! A missing/unreadable probe (`None`) can never prove a ped is ready: every check must return
//! `Some(expected)` in strict short-circuiting order.

use crate::entity::GameThread;
use crate::mem::{USER_MAX_ADDR, USER_MIN_ADDR, veh_read};
use crate::ped::{PedContext, read_entity_field, read_ped_health, rvas};
use crate::pools::{EntityKey, pack_gen_bits};

/// Known fault RVA when issuing a task to an unsettled ped (`dead / ragdoll / falling / getting up`).
pub const UNSETTLED_TASK_FAULT_RVA: u64 = 0x013B_42CF;

/// Ordered readiness predicates checked before issuing a task to a ped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskGateCondition {
    /// Ped exists in the pool (valid pointer, vtable, and live generation when known).
    Present,
    /// Ped is dead or dying (`health <= 0.0` or `health_comp_is_dead` / `is_ped_dead`).
    DeadOrDying,
    /// Ped is ragdolling (`ped_ragdoll_state_comp + 0x4AC & 0xF == 6`).
    Ragdoll,
    /// Ped is falling (`ped_shooting_comp + 0xE5B & 0x40 != 0` or `PED::IS_PED_FALLING`).
    Falling,
    /// Ped is getting up (`TASK::IS_PED_GETTING_UP` inner `0x05E53590`).
    GettingUp,
}

/// Ordered condition/expected pairs. Any `None` or mismatch immediately returns `false`.
pub const TASK_GATE_CHECKS: [(TaskGateCondition, bool); 5] = [
    (TaskGateCondition::Present, true),
    (TaskGateCondition::DeadOrDying, false),
    (TaskGateCondition::Ragdoll, false),
    (TaskGateCondition::Falling, false),
    (TaskGateCondition::GettingUp, false),
];

/// Pure fail-closed task readiness evaluator.
///
/// Short-circuits on the first missing (`None`) or blocking (`Some(!expected)`) check.
#[inline]
pub fn task_gate_ready(mut ask: impl FnMut(TaskGateCondition) -> Option<bool>) -> bool {
    TASK_GATE_CHECKS
        .into_iter()
        .all(|(condition, expected)| ask(condition) == Some(expected))
}

/// Backend probe trait for [`can_take_task_with_probe`], allowing deterministic headless tests.
pub trait PedTaskProbe {
    fn probe_condition(&mut self, ped: u64, condition: TaskGateCondition) -> Option<bool>;
}

/// Evaluates whether `ped` is ready to receive a task using any [`PedTaskProbe`].
#[inline]
pub fn can_take_task_with_probe(probe: &mut impl PedTaskProbe, ped: u64) -> bool {
    task_gate_ready(|condition| probe.probe_condition(ped, condition))
}

/// Live game-thread check: returns `true` iff `ped` is positively confirmed present, alive,
/// not ragdolling, not falling, and not getting up.
///
/// Rewritten directly against our verified 1.0.2.1 RVAs (zero `scrThread` dependency):
/// - `Present`: pointer bounds + vtable sanity + `ped_slab.slot_if_live` (with optional ABA key).
/// - `DeadOrDying`: `read_ped_health` (`health <= 0.0`) and `is_ped_dead` (`0x04E3FA30`).
/// - `Ragdoll`: `ped_ragdoll_state_comp` (`0x050F21C0`, `u32[+0x4AC] & 0xF == 6`).
/// - `Falling`: `ped_shooting_comp` (`0x04FA1860`, `u8[+0xE5B] & 0x40`) with fallback
///   `ped_is_falling` (`0x02144E40`).
/// - `GettingUp`: `ped_is_getting_up` (`0x05E53590`, verified from `TASK::IS_PED_GETTING_UP`
///   handler `0x044C0660`).
pub fn can_take_task(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    key: Option<EntityKey>,
) -> bool {
    let mut probe = LivePedTaskProbe { gt, ctx, key };
    can_take_task_with_probe(&mut probe, ped)
}

struct LivePedTaskProbe<'a> {
    gt: &'a GameThread,
    ctx: &'a PedContext<'a>,
    key: Option<EntityKey>,
}

impl LivePedTaskProbe<'_> {
    fn check_present(&self, ped: u64) -> Option<bool> {
        let ped_u = ped as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&ped_u) {
            return Some(false);
        }
        if let Some(slab) = self.ctx.ped_slab {
            let expected_gen = self.key.map(|k| pack_gen_bits(k.generation));
            if slab.slot_if_live(ped_u, expected_gen).is_none() {
                return Some(false);
            }
        }
        let vt = read_entity_field::<u64>(self.ctx.ped_slab, ped, 0)? as usize;
        Some((USER_MIN_ADDR..USER_MAX_ADDR).contains(&vt))
    }

    fn check_dead_or_dying(&self, ped: u64) -> Option<bool> {
        // Primary: CHealthComponent cur health (`<= 0.0` is dead/dying).
        if let Some((cur, _max)) = read_ped_health(self.gt, self.ctx, ped, false) {
            if cur <= 0.0 {
                return Some(true);
            }
            // Also check `is_ped_dead(u32 ent_id)` if available (covers dying/fatally injured).
            let ent_id =
                read_entity_field::<u32>(self.ctx.ped_slab, ped, self.ctx.rvas.ped_entity_id)
                    .unwrap_or(0);
            if ent_id != 0 {
                let rva_dead = rvas::resolve_rva(self.ctx.rvas, "is_ped_dead", rvas::RVA_IS_PED_DEAD);
                if self.ctx.base >= USER_MIN_ADDR as u64 && rva_dead != 0 {
                    // SAFETY: verified `(u32 ent_id) -> u8` leaf predicate (`rvas.json:785`).
                    let f: extern "system" fn(u32) -> u8 =
                        unsafe { core::mem::transmute((self.ctx.base + rva_dead) as usize) };
                    if f(ent_id) != 0 {
                        return Some(true);
                    }
                }
            }
            return Some(false);
        }
        None
    }

    fn check_ragdoll(&self, ped: u64) -> Option<bool> {
        if self.ctx.base < USER_MIN_ADDR as u64 {
            return None;
        }
        let ent_id =
            read_entity_field::<u32>(self.ctx.ped_slab, ped, self.ctx.rvas.ped_entity_id)?;
        if ent_id == 0 {
            return None;
        }
        let rva_rag = rvas::resolve_rva(
            self.ctx.rvas,
            "ped_ragdoll_state_comp",
            rvas::RVA_PED_RAGDOLL_STATE_COMP,
        );
        if rva_rag == 0 {
            return None;
        }
        // SAFETY: verified `(u32 ent_id) -> comp*` ECS getter (`rvas.json:959`).
        let get_comp: extern "system" fn(u32) -> u64 =
            unsafe { core::mem::transmute((self.ctx.base + rva_rag) as usize) };
        let comp = get_comp(ent_id);
        if (comp as usize) < USER_MIN_ADDR {
            // No ragdoll state component means the ped is not ragdolling.
            return Some(false);
        }
        let word = veh_read::<u32>((comp + rvas::OFF_RAGDOLL_STATE_WORD) as usize)?;
        Some((word & 0xF) == rvas::RAGDOLL_STATE_RAGDOLLING)
    }

    fn check_falling(&self, ped: u64) -> Option<bool> {
        if self.ctx.base < USER_MIN_ADDR as u64 {
            return None;
        }
        // Fast path: ECS `ped_shooting_comp` (`+0xE5B & 0x40`).
        let ent_id =
            read_entity_field::<u32>(self.ctx.ped_slab, ped, self.ctx.rvas.ped_entity_id)
                .unwrap_or(0);
        if ent_id != 0 {
            let rva_sc = rvas::resolve_rva(
                self.ctx.rvas,
                "ped_shooting_comp",
                rvas::RVA_PED_SHOOTING_COMP,
            );
            if rva_sc != 0 {
                // SAFETY: verified `(u32 ent_id) -> comp*` ECS getter.
                let get_comp: extern "system" fn(u32) -> u64 =
                    unsafe { core::mem::transmute((self.ctx.base + rva_sc) as usize) };
                let comp = get_comp(ent_id);
                if (comp as usize) >= USER_MIN_ADDR
                    && let Some(b) = veh_read::<u8>((comp + rvas::OFF_SHOOTING_COMP_FALLING) as usize)
                {
                    return Some((b & rvas::MASK_SHOOTING_COMP_FALLING) != 0);
                }
            }
        }
        // Fallback: `PED::IS_PED_FALLING(CPed*) -> u8` (`0x02144E40`).
        let rva_fall = rvas::resolve_rva(self.ctx.rvas, "ped_is_falling", rvas::RVA_PED_IS_FALLING);
        if rva_fall == 0 {
            return None;
        }
        // SAFETY: verified `(CPed*) -> u8` predicate (`rvas.json:1079`).
        let f: extern "system" fn(u64) -> u8 =
            unsafe { core::mem::transmute((self.ctx.base + rva_fall) as usize) };
        Some(f(ped) != 0)
    }

    fn check_getting_up(&self, ped: u64) -> Option<bool> {
        if self.ctx.base < USER_MIN_ADDR as u64 {
            return None;
        }
        let rva_up =
            rvas::resolve_rva(self.ctx.rvas, "ped_is_getting_up", rvas::RVA_PED_IS_GETTING_UP);
        if rva_up == 0 {
            return None;
        }
        // SAFETY: verified `(CPed*) -> u8` inner of `TASK::IS_PED_GETTING_UP` (`0x044C0660` -> `0x05E53590`).
        let f: extern "system" fn(u64) -> u8 =
            unsafe { core::mem::transmute((self.ctx.base + rva_up) as usize) };
        Some(f(ped) != 0)
    }
}

impl PedTaskProbe for LivePedTaskProbe<'_> {
    fn probe_condition(&mut self, ped: u64, condition: TaskGateCondition) -> Option<bool> {
        match condition {
            TaskGateCondition::Present => self.check_present(ped),
            TaskGateCondition::DeadOrDying => self.check_dead_or_dying(ped),
            TaskGateCondition::Ragdoll => self.check_ragdoll(ped),
            TaskGateCondition::Falling => self.check_falling(ped),
            TaskGateCondition::GettingUp => self.check_getting_up(ped),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeTaskProbe {
        present: Option<bool>,
        dead: Option<bool>,
        ragdoll: Option<bool>,
        falling: Option<bool>,
        getting_up: Option<bool>,
        calls: Vec<TaskGateCondition>,
    }

    impl FakeTaskProbe {
        fn healthy() -> Self {
            Self {
                present: Some(true),
                dead: Some(false),
                ragdoll: Some(false),
                falling: Some(false),
                getting_up: Some(false),
                calls: Vec::new(),
            }
        }
    }

    impl PedTaskProbe for FakeTaskProbe {
        fn probe_condition(&mut self, _ped: u64, condition: TaskGateCondition) -> Option<bool> {
            self.calls.push(condition);
            match condition {
                TaskGateCondition::Present => self.present,
                TaskGateCondition::DeadOrDying => self.dead,
                TaskGateCondition::Ragdoll => self.ragdoll,
                TaskGateCondition::Falling => self.falling,
                TaskGateCondition::GettingUp => self.getting_up,
            }
        }
    }

    #[test]
    fn only_fully_confirmed_peds_are_tasked() {
        assert!(task_gate_ready(|c| Some(c == TaskGateCondition::Present)));
        for (missing, _) in TASK_GATE_CHECKS {
            assert!(
                !task_gate_ready(|c| (c != missing).then_some(c == TaskGateCondition::Present)),
                "missing reply for {missing:?} must fail closed"
            );
        }
    }

    #[test]
    fn confirmed_blockers_stop_before_later_checks() {
        for (index, (blocked, expected)) in TASK_GATE_CHECKS.into_iter().enumerate() {
            let mut calls = Vec::new();
            assert!(!task_gate_ready(|c| {
                calls.push(c);
                Some(if c == blocked {
                    !expected
                } else {
                    c == TaskGateCondition::Present
                })
            }));
            assert_eq!(calls.len(), index + 1);
        }
    }

    #[test]
    fn fake_probe_gates_every_unsettled_condition() {
        let mut ok = FakeTaskProbe::healthy();
        assert!(can_take_task_with_probe(&mut ok, 0x1000));
        assert_eq!(ok.calls.len(), 5);

        let mut dead = FakeTaskProbe::healthy();
        dead.dead = Some(true);
        assert!(!can_take_task_with_probe(&mut dead, 0x1000));
        assert_eq!(dead.calls, vec![TaskGateCondition::Present, TaskGateCondition::DeadOrDying]);

        let mut ragdoll = FakeTaskProbe::healthy();
        ragdoll.ragdoll = Some(true);
        assert!(!can_take_task_with_probe(&mut ragdoll, 0x1000));
        assert_eq!(ragdoll.calls.len(), 3);

        let mut falling = FakeTaskProbe::healthy();
        falling.falling = Some(true);
        assert!(!can_take_task_with_probe(&mut falling, 0x1000));
        assert_eq!(falling.calls.len(), 4);

        let mut getting_up = FakeTaskProbe::healthy();
        getting_up.getting_up = Some(true);
        assert!(!can_take_task_with_probe(&mut getting_up, 0x1000));
        assert_eq!(getting_up.calls.len(), 5);

        let mut missing_up = FakeTaskProbe::healthy();
        missing_up.getting_up = None;
        assert!(!can_take_task_with_probe(&mut missing_up, 0x1000));
    }
}
