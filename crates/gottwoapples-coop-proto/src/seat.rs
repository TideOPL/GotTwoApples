// SPDX-License-Identifier: GPL-3.0-or-later
//! Which seat the local player reports in their `STATE`: the rules every client follows so that a
//! passenger never claims the driver's seat of a car someone else drives (on the server, a seat 0
//! claim is what makes a player a car's driver and controller).
//!
//! The game is asked first: the seat the player really sits in. When it cannot say (the reader is
//! missing, or the player is getting in or out), the client works it out, and that guess is
//! sticky: once a passenger in a car, a passenger until they leave that car for longer than
//! [`LEAVE_GRACE_MS`] or the game says they sit at the wheel. A seat the client put the player in
//! itself (the trainer's F / pad Y next to another player's car) counts as known; so does someone
//! else driving the car. Only a car nobody else drives, with no other clue, is taken as driven by
//! the player.
//!
//! Pure logic, shared by the trainer (`src/coop.rs`) and the test bots (`gottwoapples-bots`), which feed
//! it a flaky "game" to check that passengers never claim the wheel.

/// The driver's seat.
pub const DRIVER_SEAT: u8 = 0;
/// Out of a car this long (ms) and it counts as left: back in it after that, the seat is worked
/// out afresh. A shorter gap (a frame where the game reports no car while a seat warp completes) is
/// not leaving.
pub const LEAVE_GRACE_MS: f64 = 1500.0;

/// What the client knows this tick about where the local player sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SeatInput {
    /// The car the player sits in: anything that stays the same while they are in it (the
    /// trainer uses the car's address in the game); 0 = on foot.
    pub car: u64,
    /// The seat the game says they sit in (0 = driver), when it could be read.
    pub game_seat: Option<u8>,
    /// The passenger seat the client put them in itself, in this car.
    pub placed_seat: Option<u8>,
    /// Another connected player drives this car, as the newest snapshots say.
    pub other_driver: bool,
    /// The lowest passenger seat nobody else sits in.
    pub free_seat: u8,
}

/// Why a seat was chosen (for the log).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeatWhy {
    /// The game says so.
    Game,
    /// The client put the player in that seat.
    Placed,
    /// They were already a passenger in this car.
    Sticky,
    /// Another player drives the car.
    OtherDriver,
    /// Nobody else drives it and the game cannot say: the wheel.
    Alone,
}

impl SeatWhy {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Game => "the game says so",
            Self::Placed => "you were put in that seat",
            Self::Sticky => "you were a passenger in it already",
            Self::OtherDriver => "another player drives it",
            Self::Alone => "nobody else drives it",
        }
    }
}

/// The seat to report, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeatChoice {
    pub seat: u8,
    pub why: SeatWhy,
}

impl SeatChoice {
    pub fn is_driver(&self) -> bool {
        self.seat == DRIVER_SEAT
    }
}

/// Remembers the player's seat from one tick to the next.
#[derive(Clone, Debug, Default)]
pub struct SeatKeeper {
    car: u64,
    /// The passenger seat they hold in `car` (None: not known to be a passenger).
    passenger: Option<u8>,
    away_since: Option<f64>,
    last: Option<(u64, u8)>,
}

impl SeatKeeper {
    /// The seat to report now (`now_ms`: any steady millisecond clock), None on foot; and whether
    /// the car or seat differs from the last call (worth a log line).
    pub fn decide(&mut self, now_ms: f64, input: SeatInput) -> (Option<SeatChoice>, bool) {
        let choice = self.choose(now_ms, input);
        let key = choice.map(|c| (input.car, c.seat));
        let changed = key != self.last;
        self.last = key;
        (choice, changed)
    }

    fn choose(&mut self, now_ms: f64, input: SeatInput) -> Option<SeatChoice> {
        if input.car == 0 {
            let since = *self.away_since.get_or_insert(now_ms);
            if now_ms - since > LEAVE_GRACE_MS {
                self.car = 0;
                self.passenger = None;
            }
            return None;
        }
        self.away_since = None;
        if input.car != self.car {
            self.car = input.car;
            self.passenger = None;
        }
        let pick = |seat: u8, why: SeatWhy| SeatChoice { seat, why };
        let choice = if let Some(s) = input.game_seat {
            pick(s, SeatWhy::Game)
        } else if let Some(s) = input.placed_seat.filter(|&s| s != DRIVER_SEAT) {
            pick(s, SeatWhy::Placed)
        } else if let Some(s) = self.passenger {
            pick(s, SeatWhy::Sticky)
        } else if input.other_driver {
            pick(input.free_seat.max(1), SeatWhy::OtherDriver)
        } else {
            pick(DRIVER_SEAT, SeatWhy::Alone)
        };
        self.passenger = (!choice.is_driver()).then_some(choice.seat);
        Some(choice)
    }

    /// The passenger seat held in the current car, if known.
    pub fn passenger_seat(&self) -> Option<u8> {
        self.passenger
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAR: u64 = 0xCA2;

    fn input(game_seat: Option<u8>, placed_seat: Option<u8>, other_driver: bool) -> SeatInput {
        SeatInput { car: CAR, game_seat, placed_seat, other_driver, free_seat: 1 }
    }

    #[test]
    fn a_passenger_stays_a_passenger_when_the_clues_flicker() {
        let mut k = SeatKeeper::default();
        // Put in seat 1 of a car someone drives.
        let (c, changed) = k.decide(0.0, input(None, Some(1), true));
        assert_eq!(c, Some(SeatChoice { seat: 1, why: SeatWhy::Placed }));
        assert!(changed);
        // The client forgets where it put you, the driver's state flickers, the game cannot say:
        // still seat 1, never the wheel.
        for t in 1..200u32 {
            let other = t % 3 != 0;
            let (c, changed) = k.decide(f64::from(t) * 16.0, input(None, None, other));
            assert_eq!(c.map(|c| c.seat), Some(1), "tick {t}");
            assert!(!changed);
        }
        // A frame or two without a car (a warp finishing) is not leaving.
        assert_eq!(k.decide(4000.0, SeatInput { car: 0, ..input(None, None, false) }).0, None);
        assert_eq!(k.decide(4100.0, input(None, None, false)).0.map(|c| c.seat), Some(1));
        // The game says you moved to the wheel: the driver from then on.
        let (c, changed) = k.decide(4200.0, input(Some(0), None, false));
        assert_eq!(c, Some(SeatChoice { seat: 0, why: SeatWhy::Game }));
        assert!(changed);
        assert_eq!(k.decide(4300.0, input(None, None, false)).0.map(|c| c.seat), Some(0));
    }

    #[test]
    fn leaving_the_car_ends_it_and_a_car_nobody_drives_is_yours() {
        let mut k = SeatKeeper::default();
        assert_eq!(k.decide(0.0, input(None, None, true)).0.map(|c| (c.seat, c.why)), Some((1, SeatWhy::OtherDriver)));
        // Out for longer than the grace, then back in the same car with nobody at the wheel.
        assert_eq!(k.decide(100.0, SeatInput { car: 0, ..input(None, None, false) }).0, None);
        assert_eq!(k.decide(100.0 + LEAVE_GRACE_MS + 1.0, SeatInput { car: 0, ..input(None, None, false) }).0, None);
        let (c, _) = k.decide(3000.0, input(None, None, false));
        assert_eq!(c, Some(SeatChoice { seat: 0, why: SeatWhy::Alone }));
        // Another car: worked out afresh (someone drives this one).
        let (c, changed) = k.decide(3100.0, SeatInput { car: 0xB0B, free_seat: 2, ..input(None, None, true) });
        assert_eq!(c, Some(SeatChoice { seat: 2, why: SeatWhy::OtherDriver }));
        assert!(changed);
    }

    #[test]
    fn the_game_is_believed_first() {
        let mut k = SeatKeeper::default();
        // The game says seat 2 although the client put you in seat 1.
        assert_eq!(k.decide(0.0, input(Some(2), Some(1), true)).0.map(|c| c.seat), Some(2));
        // The game says you drive although someone else does too: reported as it is (the server
        // turns the claim down while they are connected).
        assert_eq!(k.decide(10.0, input(Some(0), None, true)).0, Some(SeatChoice { seat: 0, why: SeatWhy::Game }));
        // A placed seat of 0 means nothing.
        let mut k = SeatKeeper::default();
        assert_eq!(k.decide(0.0, input(None, Some(0), false)).0.map(|c| c.why), Some(SeatWhy::Alone));
    }
}
