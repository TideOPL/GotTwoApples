//! Police in co-op: the pure parts of what `hook.rs` reads from the game
//! (docs/research/police/NOTES.md).
//!
//! - The siren state lives in the door-lock component byte +0x60, bits 3-5 ([`siren_state_of`]).
//! - The game's dispatched units are a 110-slot table of records holding the unit's ped-pool
//!   handle; [`pool_handle_index`] resolves a handle as the game's dispatch collector does.
//! - [`DispatchView`] says what is a dispatched unit's: a unit (a person in the table), a car with
//!   a unit in any seat, or a car a unit sat in lately. Those are never this game's traffic (the
//!   owner's scan leaves them out) and never swept (a follower keeps its own cops).
//!
//! Nothing here touches the game.

/// The door-lock component's siren bits (+0x60, bits 3-5).
pub const SIREN_BITS: u8 = 0x38;
/// The highest siren state the game takes (`_SET_EMERGENCY_VEHICLE_SIREN_STATE` clamps to it).
pub const MAX_SIREN_STATE: u8 = 5;

/// The siren state (0-5) from the door-lock component byte +0x60. A value above 5 (not one the
/// game writes) reads as 0.
pub fn siren_state_of(byte: u8) -> u8 {
    let s = (byte & SIREN_BITS) >> 3;
    if s > MAX_SIREN_STATE { 0 } else { s }
}

/// The slot index of a ped-pool handle, as `dispatch_collect_for_ped` (0x003F1544) checks it: index
/// in the low 17 bits (0x1FFFF = none), below the pool's size, its slot flags holding every bit of
/// the pool's live mask, and the slot's generation (flags bits 17-26) equal to the handle's upper
/// bits (which must fit in them). `slot_flags` reads a slot's flags word.
pub fn pool_handle_index(h: u32, max: u32, mask: u32, slot_flags: impl Fn(u32) -> Option<u32>) -> Option<u32> {
    let idx = h & 0x1_FFFF;
    if idx == 0x1_FFFF || idx >= max {
        return None;
    }
    let fl = slot_flags(idx)?;
    if fl & mask != mask || (fl & 0x07FE_0000) != (h & 0xFFFE_0000) {
        return None;
    }
    Some(idx)
}

/// What is this game's dispatched police: the units (people in the dispatch table) and the cars
/// they sat in lately (still theirs after the units got out to chase on foot).
#[derive(Clone, Debug, Default)]
pub struct DispatchView {
    units: Vec<u64>,
    cars: Vec<u64>,
}

impl DispatchView {
    pub fn new(mut units: Vec<u64>, mut cars: Vec<u64>) -> Self {
        units.sort_unstable();
        units.dedup();
        cars.sort_unstable();
        cars.dedup();
        Self { units, cars }
    }

    pub fn is_empty(&self) -> bool {
        self.units.is_empty() && self.cars.is_empty()
    }

    pub fn units(&self) -> &[u64] {
        &self.units
    }

    pub fn cars(&self) -> &[u64] {
        &self.cars
    }

    /// A person in the dispatch table.
    pub fn is_unit(&self, ped: u64) -> bool {
        self.units.binary_search(&ped).is_ok()
    }

    /// A unit sits in one of these seats (the car is to be remembered as theirs).
    pub fn manned(&self, occupants: &[u64]) -> bool {
        occupants.iter().any(|&o| self.is_unit(o))
    }

    /// A dispatched unit's car: a unit in any seat, or one lately.
    pub fn is_unit_car(&self, car: u64, occupants: &[u64]) -> bool {
        self.cars.binary_search(&car).is_ok() || self.manned(occupants)
    }

    /// For the owner's traffic scan: a car to leave out (it goes as a police unit).
    pub fn scan_skips_car(&self, car: u64, occupants: &[u64]) -> bool {
        self.is_unit_car(car, occupants)
    }

    /// For the owner's traffic scan: a person on foot to leave out.
    pub fn scan_skips_ped(&self, ped: u64) -> bool {
        self.is_unit(ped)
    }

    /// For a follower's sweep: what it must never remove, to add to its exclusions (units and
    /// their cars; a car with a unit in a seat is kept because its occupant is excluded).
    pub fn sweep_exclusions(&self) -> impl Iterator<Item = u64> + '_ {
        self.units.iter().chain(&self.cars).copied()
    }
}

/// Cars dispatched units sat in, and when (ms of any clock) they last did: kept for `keep_ms`
/// after the last unit got out, or until the car is gone.
#[derive(Clone, Debug, Default)]
pub struct UnitCars {
    seen: Vec<(u64, u64)>,
}

impl UnitCars {
    pub const fn new() -> Self {
        Self { seen: Vec::new() }
    }

    /// Car `car` had a unit in it at `now_ms`.
    pub fn note(&mut self, car: u64, now_ms: u64) {
        match self.seen.iter_mut().find(|c| c.0 == car) {
            Some(c) => c.1 = now_ms,
            None => self.seen.push((car, now_ms)),
        }
    }

    /// The cars still theirs at `now_ms` (`alive`: the car is still in the game).
    pub fn current(&mut self, now_ms: u64, keep_ms: u64, alive: impl Fn(u64) -> bool) -> Vec<u64> {
        self.seen.retain(|&(c, at)| now_ms.saturating_sub(at) < keep_ms && alive(c));
        self.seen.iter().map(|c| c.0).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn siren_state_is_bits_3_to_5_of_the_door_lock_byte() {
        assert_eq!(siren_state_of(0x00), 0);
        // Headlight state (bits 0-2) does not count.
        assert_eq!(siren_state_of(0x07), 0);
        assert_eq!(siren_state_of(1 << 3), 1);
        assert_eq!(siren_state_of((3 << 3) | 0x05), 3);
        assert_eq!(siren_state_of((5 << 3) | 0xC0), 5);
        // 6 and 7 are not states the game writes.
        assert_eq!(siren_state_of(6 << 3), 0);
        assert_eq!(siren_state_of(7 << 3), 0);
        for s in 0..=MAX_SIREN_STATE {
            assert_eq!(siren_state_of(s << 3), s);
        }
    }

    #[test]
    fn pool_handles_resolve_as_the_dispatch_collector_does() {
        const MASK: u32 = 0x8000_0000 | 0x0001;
        // Slot 5, generation 3 (bits 17-26), live.
        let flags = |i: u32| -> Option<u32> {
            match i {
                5 => Some(MASK | (3 << 17)),
                6 => Some(3 << 17),        // not live
                7 => Some(MASK | (4 << 17)), // another generation
                _ => None,
            }
        };
        assert_eq!(pool_handle_index(5 | (3 << 17), 100, MASK, flags), Some(5));
        assert_eq!(pool_handle_index(0x1_FFFF, 100, MASK, flags), None, "none");
        assert_eq!(pool_handle_index(5 | (2 << 17), 100, MASK, flags), None, "stale generation");
        assert_eq!(pool_handle_index(6 | (3 << 17), 100, MASK, flags), None, "freed slot");
        assert_eq!(pool_handle_index(7 | (3 << 17), 100, MASK, flags), None, "reused slot");
        assert_eq!(pool_handle_index(5 | (3 << 17), 5, MASK, flags), None, "beyond the pool");
        assert_eq!(pool_handle_index(9 | (3 << 17), 100, MASK, flags), None, "unreadable flags");
        // Upper bits the slot cannot hold never match.
        assert_eq!(pool_handle_index(5 | (3 << 17) | 0x8000_0000, 100, MASK, flags), None);
    }

    #[test]
    fn dispatched_units_and_their_cars_are_never_traffic_and_never_swept() {
        let (cop, cop2, walker, driver) = (0x100, 0x110, 0x200, 0x300);
        let (patrol, parked_patrol, taxi) = (0xA00, 0xB00, 0xC00);
        let v = DispatchView::new(vec![cop2, cop, cop], vec![parked_patrol]);
        assert_eq!(v.units(), &[cop, cop2]);
        // Owner's scan: a car with a unit in any seat, or one they left, goes as police.
        assert!(v.scan_skips_car(patrol, &[driver, cop]));
        assert!(v.scan_skips_car(parked_patrol, &[]));
        assert!(!v.scan_skips_car(taxi, &[driver]));
        assert!(v.manned(&[cop2]) && !v.manned(&[driver]));
        // Units on foot too; ordinary people stay traffic.
        assert!(v.scan_skips_ped(cop) && v.scan_skips_ped(cop2));
        assert!(!v.scan_skips_ped(walker));
        // Follower's sweep: units and their cars join the exclusions; the sweep keeps every car
        // with an excluded person in it.
        let mut ex: Vec<u64> = v.sweep_exclusions().collect();
        ex.sort_unstable();
        assert_eq!(ex, vec![cop, cop2, parked_patrol]);
        let swept = |car: u64, occupants: &[u64]| !ex.contains(&car) && !occupants.iter().any(|o| ex.contains(o));
        assert!(!swept(patrol, &[driver, cop]), "a patrol car with a cop in it stays");
        assert!(!swept(parked_patrol, &[]), "their empty car stays");
        assert!(swept(taxi, &[driver]), "traffic is still swept");
        assert!(DispatchView::default().is_empty());
        assert!(!DispatchView::default().scan_skips_car(taxi, &[cop]), "no table read: nothing is police");
    }

    #[test]
    fn unit_cars_stay_theirs_for_a_while_after_the_units_got_out() {
        let mut c = UnitCars::default();
        c.note(0xA00, 1_000);
        c.note(0xB00, 1_000);
        c.note(0xA00, 50_000);
        assert_eq!(c.current(60_000, 90_000, |_| true), vec![0xA00, 0xB00]);
        // B: 90 s since a unit sat in it; A: gone from the game.
        assert_eq!(c.current(91_000, 90_000, |car| car != 0xA00), Vec::<u64>::new());
    }
}
