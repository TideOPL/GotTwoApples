// SPDX-License-Identifier: GPL-3.0-or-later
//! Guards around the game's deferred delete (`destroy_entity`), for every removal the co-op code
//! makes (docs/research/traffic/NOTES.md, 2.5 and 2.7).
//!
//! The game removes an entity in steps over several frames. `destroy_entity` writes the entity's
//! id into a ring; the game's drain (0x0138BAF0, on a game thread) checks the slot is still live
//! and hands a person to 0x024A5ED0, which marks the person's delete record and queues it for the
//! teardown, or a car to 0x02363D20. Neither looks whether the delete record still exists, and
//! `destroy_entity` refuses a second request for cars only (its record lookup is for cars). A
//! person asked to go again after the game tore it down (record gone, pool slot still live)
//! crashes the game in that drain: write to 0x14 at 0x024A5EEE, the crash two co-op players got
//! within seconds of one becoming the other's traffic follower (its sweep asked for the same
//! people every tick).
//!
//! So before every request: the entity is live in its pool this tick and the id it carries names
//! that very slot (index, kind and generation, the way the drain checks it); its delete record
//! exists and is not marked queued or being removed; and we did not ask for it in the last
//! [`REMEMBER_FOR`]. Nothing here touches the game: `hook.rs` reads it and calls `destroy_entity`.

use std::time::{Duration, Instant};

/// A request is not repeated for this long (the entity normally goes within a few frames).
pub const REMEMBER_FOR: Duration = Duration::from_secs(10);
/// At most this many requests remembered (the oldest is forgotten first).
const MAX_REMEMBERED: usize = 512;
/// The removal summary is written at most this often.
pub const REPORT_EVERY: Duration = Duration::from_secs(5);

/// Pool kind in an entity id (bits 17..=21) and in `entity + 0x30`.
pub const KIND_CAR: u32 = 2;
pub const KIND_PERSON: u32 = 3;

/// A person's delete record (`ped_delete_record` 0x04E59150, by entity id): flags byte at +0x10
/// (2: the game is removing it, tested by 0x00C572C0 and 0x02363EC0; 4: torn down, set by
/// 0x024A5B10), and bit 0 of the u32 at +0x14 (queued for the teardown, set by 0x024A5ED0).
pub const PED_REC_FLAGS_OFF: u64 = 0x10;
pub const PED_REC_REMOVING: u8 = 0x6;
pub const PED_REC_QUEUED_OFF: u64 = 0x14;
/// A car's delete record (`veh_delete_record` 0x04DB6340, by entity id): u32 at +0x6A0 (the
/// game's own car removal 0x02363D20 refuses a car with 0xA set; it sets 2 while it runs), and
/// bit 0 of the u32 at +0x6A4 (queued, set by `destroy_entity`).
pub const VEH_REC_FLAGS_OFF: u64 = 0x6A0;
pub const VEH_REC_REMOVING: u32 = 0xA;
pub const VEH_REC_QUEUED_OFF: u64 = 0x6A4;

/// Whether entity id `id` names pool slot `idx` (slot flags `slot_flags`) of pool kind `kind`, as
/// the game's drain checks it: index in bits 0..=16, kind in 17..=21, and the generation in
/// 22..=31 equal to the slot flags' bits 17..=26. A slot used again holds a new generation.
pub fn id_names_slot(id: u32, idx: u32, slot_flags: u32, kind: u32) -> bool {
    (id & 0x1_FFFF) == idx && ((id >> 17) & 0x1F) == kind && (id >> 22) == ((slot_flags >> 17) & 0x3FF)
}

/// The delete record, as read right before a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record {
    /// Its rvas.json key is missing: not checked.
    Unknown,
    /// The game has none for it: torn down while its slot is still live.
    Missing,
    /// There: `queued` (a request is in the game's delete rings), `removing` (the game is
    /// removing it).
    Present { queued: bool, removing: bool },
}

impl Record {
    /// A person's record from its flags byte (+0x10) and queued word (+0x14).
    pub fn person(flags: u8, queued_word: u32) -> Self {
        Self::Present { queued: queued_word & 1 != 0, removing: flags & PED_REC_REMOVING != 0 }
    }

    /// A car's record from its flags (+0x6A0) and queued word (+0x6A4).
    pub fn car(flags: u32, queued_word: u32) -> Self {
        Self::Present { queued: queued_word & 1 != 0, removing: flags & VEH_REC_REMOVING != 0 }
    }
}

/// What was found right before a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    /// Live in its pool this tick, and its id names that slot.
    pub live: bool,
    pub record: Record,
}

/// What becomes of a removal request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Asked the game to remove it.
    Remove,
    /// Not live in its pool any more (or the slot holds another entity now).
    Gone,
    /// We asked for it lately: it is on its way out.
    AskedLately,
    /// Already in the game's delete rings.
    Queued,
    /// The game is removing it.
    Removing,
    /// No delete record: the game tore it down already (asking again crashes the game).
    NoRecord,
    /// The record cannot be checked (key missing) and the caller needs it checked.
    Unchecked,
}

/// Decides a request. `need_record`: the entity is the game's own (the follower's sweep), so its
/// delete record must be checked; our own copies are removed on the live check when it cannot be.
pub fn decide(p: Probe, asked_lately: bool, need_record: bool) -> Verdict {
    if !p.live {
        return Verdict::Gone;
    }
    if asked_lately {
        return Verdict::AskedLately;
    }
    match p.record {
        Record::Missing => Verdict::NoRecord,
        Record::Present { removing: true, .. } => Verdict::Removing,
        Record::Present { queued: true, .. } => Verdict::Queued,
        Record::Present { .. } => Verdict::Remove,
        Record::Unknown if need_record => Verdict::Unchecked,
        Record::Unknown => Verdict::Remove,
    }
}

/// The follower's sweep removes a car after the people in it, and only when each of them was
/// asked to go now, is on its way out or is gone: never a car whose driver the game is tearing
/// down at that moment, nor one with someone in it that could not be checked.
pub fn car_may_follow(occupants: &[Verdict]) -> bool {
    occupants.iter().all(|v| matches!(v, Verdict::Remove | Verdict::AskedLately | Verdict::Queued | Verdict::Gone))
}

/// What a follower may sweep of its own traffic: (cars, people). A kind only while the game's
/// population of it is held at 0 (else the game makes new traffic as fast as it goes and the sweep
/// churns through the delete ring), and only with the delete records checkable: a car's own, and
/// a person's for the people in it.
pub fn sweep_kinds(cars_held: bool, people_held: bool, car_record_key: bool, person_record_key: bool) -> (bool, bool) {
    (cars_held && car_record_key && person_record_key, people_held && person_record_key)
}

/// Counts for the removal summary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub cars: u32,
    pub people: u32,
    pub gone: u32,
    pub asked_lately: u32,
    pub queued: u32,
    pub removing: u32,
    pub no_record: u32,
    pub unchecked: u32,
    /// Cars the sweep left for later: someone in them could not go now.
    pub cars_kept: u32,
}

impl Tally {
    pub const fn new() -> Self {
        Self { cars: 0, people: 0, gone: 0, asked_lately: 0, queued: 0, removing: 0, no_record: 0, unchecked: 0, cars_kept: 0 }
    }

    pub fn add(&mut self, v: Verdict, car: bool) {
        let n = match v {
            Verdict::Remove if car => &mut self.cars,
            Verdict::Remove => &mut self.people,
            Verdict::Gone => &mut self.gone,
            Verdict::AskedLately => &mut self.asked_lately,
            Verdict::Queued => &mut self.queued,
            Verdict::Removing => &mut self.removing,
            Verdict::NoRecord => &mut self.no_record,
            Verdict::Unchecked => &mut self.unchecked,
        };
        *n = n.saturating_add(1);
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// One log line ("" when nothing happened).
    pub fn line(&self) -> String {
        let mut not = Vec::new();
        for (n, what) in [
            (self.asked_lately, "asked for lately"),
            (self.queued, "already queued by the game"),
            (self.removing, "being removed by the game"),
            (self.no_record, "without a delete record (torn down already)"),
            (self.unchecked, "not checkable (delete record key missing)"),
            (self.gone, "gone"),
        ] {
            if n > 0 {
                not.push(format!("{n} {what}"));
            }
        }
        if self.is_empty() {
            return String::new();
        }
        let mut s = format!("{} cars, {} people asked to go", self.cars, self.people);
        if !not.is_empty() {
            s.push_str("; not asked: ");
            s.push_str(&not.join(", "));
        }
        if self.cars_kept > 0 {
            s.push_str(&format!("; {} cars left for later (someone in them could not go now)", self.cars_kept));
        }
        s
    }
}

/// Requests made lately, and the counts for the summary.
#[derive(Debug)]
pub struct RemovalBook {
    /// (entity, entity id, when asked).
    asked: Vec<(u64, u32, Instant)>,
    pub tally: Tally,
    last_report: Option<Instant>,
    /// Detailed "no delete record" lines written so far.
    pub no_record_said: u32,
}

impl Default for RemovalBook {
    fn default() -> Self {
        Self::new()
    }
}

impl RemovalBook {
    pub const fn new() -> Self {
        Self { asked: Vec::new(), tally: Tally::new(), last_report: None, no_record_said: 0 }
    }

    /// Whether this entity (same pointer, same id: a slot used again is another entity) was asked
    /// to go in the last [`REMEMBER_FOR`].
    pub fn asked_lately(&mut self, entity: u64, id: u32, now: Instant) -> bool {
        self.asked.retain(|a| now.saturating_duration_since(a.2) < REMEMBER_FOR);
        self.asked.iter().any(|a| a.0 == entity && a.1 == id)
    }

    pub fn note_asked(&mut self, entity: u64, id: u32, now: Instant) {
        if self.asked.len() >= MAX_REMEMBERED {
            self.asked.remove(0);
        }
        self.asked.push((entity, id, now));
    }

    /// The summary of what happened since the last one, at most every [`REPORT_EVERY`] and only
    /// when something happened.
    pub fn take_report(&mut self, now: Instant) -> Option<String> {
        if self.tally.is_empty() || self.last_report.is_some_and(|t| now.saturating_duration_since(t) < REPORT_EVERY) {
            return None;
        }
        self.last_report = Some(now);
        let line = self.tally.line();
        self.tally = Tally::new();
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESENT: Record = Record::Present { queued: false, removing: false };

    fn probe(live: bool, record: Record) -> Probe {
        Probe { live, record }
    }

    #[test]
    fn an_id_names_its_slot_only_with_the_same_index_kind_and_generation() {
        // Person in slot 45, generation 3 (Andy's crash: r11 = 45 * 0x400, r15 = 3).
        let flags = (3 << 17) | 0x1_FFFF;
        let id = 45 | (KIND_PERSON << 17) | (3 << 22);
        assert!(id_names_slot(id, 45, flags, KIND_PERSON));
        assert!(!id_names_slot(id, 46, flags, KIND_PERSON), "another slot");
        assert!(!id_names_slot(id, 45, flags, KIND_CAR), "a car's slot");
        assert!(!id_names_slot(id, 45, (4 << 17) | 0x1_FFFF, KIND_PERSON), "the slot holds a newer entity");
        let car = 7 | (KIND_CAR << 17) | (0x3FF << 22);
        assert!(id_names_slot(car, 7, 0x3FF << 17, KIND_CAR), "highest generation");
    }

    #[test]
    fn records_read_the_flags_the_game_tests() {
        assert_eq!(Record::person(0, 0), PRESENT);
        assert_eq!(Record::person(0x2, 0), Record::Present { queued: false, removing: true });
        assert_eq!(Record::person(0x4, 0), Record::Present { queued: false, removing: true }, "torn down");
        assert_eq!(Record::person(0x1, 0xFFFF_FFFE), PRESENT, "other bits do not count");
        assert_eq!(Record::person(0, 1), Record::Present { queued: true, removing: false });
        assert_eq!(Record::car(0x2, 0), Record::Present { queued: false, removing: true });
        assert_eq!(Record::car(0x8, 0), Record::Present { queued: false, removing: true });
        assert_eq!(Record::car(0x5, 0), PRESENT);
        assert_eq!(Record::car(0, 1), Record::Present { queued: true, removing: false });
    }

    #[test]
    fn only_a_live_entity_with_a_clean_record_is_asked_to_go() {
        assert_eq!(decide(probe(true, PRESENT), false, true), Verdict::Remove);
        assert_eq!(decide(probe(false, PRESENT), false, true), Verdict::Gone);
        assert_eq!(decide(probe(true, Record::Missing), false, false), Verdict::NoRecord, "the crash case, for copies too");
        assert_eq!(decide(probe(true, Record::Present { queued: true, removing: false }), false, true), Verdict::Queued);
        assert_eq!(decide(probe(true, Record::Present { queued: true, removing: true }), false, true), Verdict::Removing);
        assert_eq!(decide(probe(true, PRESENT), true, true), Verdict::AskedLately, "never twice");
        assert_eq!(decide(probe(false, PRESENT), true, true), Verdict::Gone);
        // Without the record key: the game's own traffic is left alone, our copies go on the live check.
        assert_eq!(decide(probe(true, Record::Unknown), false, true), Verdict::Unchecked);
        assert_eq!(decide(probe(true, Record::Unknown), false, false), Verdict::Remove);
        assert_eq!(decide(probe(true, Record::Unknown), true, false), Verdict::AskedLately);
    }

    #[test]
    fn a_request_is_not_repeated_for_ten_seconds_and_a_reused_slot_is_another_entity() {
        let mut b = RemovalBook::new();
        let t = Instant::now();
        // A person in slot 45, generation 3; the same slot used again has generation 4.
        let id = 45 | (KIND_PERSON << 17) | (3 << 22);
        let reused = 45 | (KIND_PERSON << 17) | (4 << 22);
        assert!(!b.asked_lately(0xA000, id, t));
        b.note_asked(0xA000, id, t);
        assert!(b.asked_lately(0xA000, id, t + Duration::from_millis(16)), "next tick");
        assert!(b.asked_lately(0xA000, id, t + REMEMBER_FOR - Duration::from_millis(1)));
        assert!(!b.asked_lately(0xA000, reused, t + Duration::from_secs(1)), "same slot, new generation");
        assert!(!b.asked_lately(0xB000, id, t + Duration::from_secs(1)), "another pointer");
        assert!(!b.asked_lately(0xA000, id, t + REMEMBER_FOR), "forgotten after");
        // Bounded: the oldest goes first.
        for i in 0..(MAX_REMEMBERED as u64 + 5) {
            b.note_asked(0x10_0000 + i * 0x400, 1, t);
        }
        assert!(!b.asked_lately(0x10_0000, 1, t));
        assert!(b.asked_lately(0x10_0000 + (MAX_REMEMBERED as u64 + 4) * 0x400, 1, t));
    }

    #[test]
    fn a_car_goes_only_after_everyone_in_it_could() {
        assert!(car_may_follow(&[]));
        assert!(car_may_follow(&[Verdict::Remove, Verdict::AskedLately, Verdict::Queued, Verdict::Gone]));
        assert!(!car_may_follow(&[Verdict::Remove, Verdict::Removing]), "the game is tearing the driver down");
        assert!(!car_may_follow(&[Verdict::NoRecord]));
        assert!(!car_may_follow(&[Verdict::Unchecked]));
    }

    #[test]
    fn the_sweep_runs_only_with_the_population_held_and_the_records_checkable() {
        assert_eq!(sweep_kinds(true, true, true, true), (true, true));
        // Andy's old rvas.json: no population keys, so no hold: nothing swept.
        assert_eq!(sweep_kinds(false, false, true, true), (false, false));
        assert_eq!(sweep_kinds(true, false, true, true), (true, false));
        assert_eq!(sweep_kinds(true, true, true, false), (false, false), "people in cars cannot be checked");
        assert_eq!(sweep_kinds(true, true, false, true), (false, true));
    }

    #[test]
    fn the_summary_counts_and_waits_between_lines() {
        let mut b = RemovalBook::new();
        let t = Instant::now();
        assert_eq!(b.take_report(t), None, "nothing happened");
        b.tally.add(Verdict::Remove, true);
        b.tally.add(Verdict::Remove, false);
        b.tally.add(Verdict::Remove, false);
        b.tally.add(Verdict::AskedLately, false);
        b.tally.add(Verdict::NoRecord, false);
        b.tally.cars_kept += 1;
        let line = b.take_report(t).expect("a line");
        assert_eq!(
            line,
            "1 cars, 2 people asked to go; not asked: 1 asked for lately, 1 without a delete record (torn down already); 1 cars left for later (someone in them could not go now)"
        );
        b.tally.add(Verdict::Gone, true);
        assert_eq!(b.take_report(t + Duration::from_secs(1)), None, "too soon");
        assert_eq!(b.take_report(t + REPORT_EVERY).as_deref(), Some("0 cars, 0 people asked to go; not asked: 1 gone"));
        assert!(b.tally.is_empty());
    }
}
