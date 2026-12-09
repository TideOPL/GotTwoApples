//! What to send about the local player and their car, and what to do to the copies of other
//! players and their cars, worked out from game readings (docs/research/sync-state/NOTES.md).
//! Nothing here touches the game: `hook.rs` reads the game into [`PedReading`] and car states,
//! and calls the game's setters for what [`plan_car`], [`PeerLife`], [`PeerHealth`] and
//! [`ragdoll_retrigger`] say. Times are milliseconds on any steady clock.

use tides_coop_proto::{ActionState, PedStatus, VehStatus, act, vflag, vstat};

/// What the game says about the local player this frame. `None`: not read (its rvas.json key is
/// missing, or the component is not there), so the old guess stands for it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PedReading {
    /// The ragdoll state is "ragdolling" (`ped_ragdoll_state_comp`, state 6).
    pub ragdoll: Option<bool>,
    /// The stance the locomotion is in or going to (0..=4).
    pub stance: Option<u8>,
    pub swimming: Option<bool>,
    pub under_water: Option<bool>,
    /// The game's shooting flag (`ped_is_shooting`).
    pub shooting: Option<bool>,
    /// The weapon's next-shot timer moved on this frame (a shot left the gun).
    pub shot_timer: bool,
    /// Health 0 or below.
    pub dead: Option<bool>,
}

/// Something about the local player that changed, for one log line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PedEvent {
    Ragdoll(bool),
    Swimming(bool),
    UnderWater(bool),
    Died,
    Alive,
    Stance(u8),
}

/// The sender's memory between frames.
#[derive(Clone, Debug, Default)]
pub struct PedSender {
    ragdoll: bool,
    shooting: bool,
    swimming: bool,
    under_water: bool,
    dead: bool,
    stance: Option<u8>,
}

impl PedSender {
    /// Puts what the game says into this frame's actions (whose flags the caller cleared): the
    /// RAGDOLL, SHOOTING, SWIMMING, UNDER_WATER and DEAD bits, the stance, one more fall when the
    /// ragdoll state comes on, and one more shot when the shooting flag comes on or the weapon
    /// timer moves (once a frame at most). Returns what changed, for the log.
    pub fn step(&mut self, r: &PedReading, a: &mut ActionState) -> Vec<PedEvent> {
        let mut ev = Vec::new();
        if let Some(on) = r.ragdoll {
            if on {
                a.flags |= act::RAGDOLL;
                if !self.ragdoll {
                    a.ragdolls = a.ragdolls.wrapping_add(1);
                }
            }
            if on != self.ragdoll {
                ev.push(PedEvent::Ragdoll(on));
            }
            self.ragdoll = on;
        }
        let shooting = r.shooting.unwrap_or(false);
        if shooting {
            a.flags |= act::SHOOTING;
        }
        if (shooting && !self.shooting) || r.shot_timer {
            a.shots = a.shots.wrapping_add(1);
        }
        self.shooting = shooting;
        if let Some(on) = r.swimming {
            if on {
                a.flags |= act::SWIMMING;
            }
            if on != self.swimming {
                ev.push(PedEvent::Swimming(on));
            }
            self.swimming = on;
        }
        if let Some(on) = r.under_water {
            if on {
                a.flags |= act::UNDER_WATER;
            }
            if on != self.under_water {
                ev.push(PedEvent::UnderWater(on));
            }
            self.under_water = on;
        }
        if let Some(dead) = r.dead {
            if dead {
                a.flags |= act::DEAD;
            }
            if dead != self.dead {
                ev.push(if dead { PedEvent::Died } else { PedEvent::Alive });
            }
            self.dead = dead;
        }
        if let Some(s) = r.stance.filter(|&s| s <= 4) {
            a.stance = s;
            if self.stance != Some(s) {
                ev.push(PedEvent::Stance(s));
            }
            self.stance = Some(s);
        }
        ev
    }
}

/// The stance to send from the locomotion component's two fields (`+0x14` current, `+0x18`
/// target): the target while it is a stance (it moves first), else the current one; None when
/// neither is (0..=4).
pub fn stance_from_loco(current: u32, target: u32) -> Option<u8> {
    [target, current].into_iter().find(|&s| s <= 4).map(|s| s as u8)
}

/// The ragdoll state nibble that means "ragdolling" (`IS_PED_RAGDOLL`).
pub const RAGDOLL_STATE_RAGDOLLING: u32 = 6;

/// Whether a ragdoll state word says ragdolling.
pub fn is_ragdoll_state(word: u32) -> bool {
    word & 0xF == RAGDOLL_STATE_RAGDOLLING
}

/// A copy of a player who is still ragdolling whose own ragdoll ended (it got up too soon) is
/// knocked over again, at most every [`RAGDOLL_RETRIGGER_MS`]. Unknown copy state: never (the
/// fall counter alone starts it).
pub fn ragdoll_retrigger(sender_ragdoll: bool, copy_ragdoll: Option<bool>, since_trigger_ms: Option<f64>) -> bool {
    sender_ragdoll && copy_ragdoll == Some(false) && since_trigger_ms.is_none_or(|t| t >= RAGDOLL_RETRIGGER_MS)
}

pub const RAGDOLL_RETRIGGER_MS: f64 = 1200.0;

/// What to do about a player's copy dying or coming back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifeStep {
    None,
    /// They died: kill the copy (it plays the game's own death).
    Kill,
    /// The copy could not be killed after [`KILL_TRIES`]: leave it (log once).
    GiveUp,
    /// They are alive again (respawned): replace the dead copy with a fresh one where they are.
    Revive,
    /// The copy died here while they live: replace it with a fresh one.
    Replace,
}

pub const KILL_TRIES: u8 = 3;
pub const KILL_RETRY_MS: f64 = 2000.0;

/// A copy's life, following its player's.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PeerLife {
    /// The copy was killed for (or died with) its player.
    killed: bool,
    tries: u8,
    last_try: Option<f64>,
    gave_up: bool,
}

impl PeerLife {
    /// One frame: whether the player is dead, whether the copy is (None = unknown).
    pub fn step(&mut self, sender_dead: bool, copy_dead: Option<bool>, now_ms: f64) -> LifeStep {
        if sender_dead {
            if copy_dead == Some(true) {
                self.killed = true;
                return LifeStep::None;
            }
            if self.gave_up {
                return LifeStep::None;
            }
            let due = self.last_try.is_none_or(|t| now_ms - t >= KILL_RETRY_MS);
            if !due {
                return LifeStep::None;
            }
            if self.tries >= KILL_TRIES {
                self.gave_up = true;
                return LifeStep::GiveUp;
            }
            self.tries += 1;
            self.last_try = Some(now_ms);
            self.killed = true;
            return LifeStep::Kill;
        }
        let step = if self.killed {
            LifeStep::Revive
        } else if copy_dead == Some(true) {
            LifeStep::Replace
        } else {
            LifeStep::None
        };
        *self = Self::default();
        step
    }

    /// The player is dead and the copy was (or is being) killed: leave it lying there.
    pub fn holding(&self) -> bool {
        self.killed || self.gave_up
    }
}

/// Keeps a copy's health at its player's share of their maximum: at most once a second, and
/// only for a change of 5% or more.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PeerHealth {
    applied: Option<f32>,
    at: Option<f64>,
}

pub const HEALTH_STEP: f32 = 0.05;
pub const HEALTH_EVERY_MS: f64 = 1000.0;

impl PeerHealth {
    /// The share (0..=1) to give the copy now, if any.
    pub fn step(&mut self, want: f32, now_ms: f64) -> Option<f32> {
        if !want.is_finite() || want <= 0.0 {
            return None;
        }
        let want = want.min(1.0);
        let changed = self.applied.is_none_or(|a| (a - want).abs() >= HEALTH_STEP);
        let due = self.at.is_none_or(|t| now_ms - t >= HEALTH_EVERY_MS);
        if !(changed && due) {
            return None;
        }
        self.applied = Some(want);
        self.at = Some(now_ms);
        Some(want)
    }
}

/// A switch set on the copy only when the wanted value differs from what was set last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edge {
    applied: Option<bool>,
}

impl Edge {
    /// The value to set now (None: already set).
    pub fn step(&mut self, want: bool) -> Option<bool> {
        if self.applied == Some(want) {
            return None;
        }
        self.applied = Some(want);
        Some(want)
    }
}

/// What to do to a copy's horn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HornAction {
    None,
    /// Sound it for this long (game units; ms per NOTES, check C8). Repeated while held.
    Play(i32),
    Stop,
}

/// Length of one horn slice, and how often a held horn is sounded again.
pub const HORN_SLICE: i32 = 300;
pub const HORN_REPEAT_MS: f64 = 250.0;

/// The copy's horn sounds in short slices while the driver holds theirs, and stops when they let
/// go (so it works whatever unit the duration is in).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HornRelay {
    on: bool,
    last_play: Option<f64>,
}

impl HornRelay {
    pub fn step(&mut self, held: bool, now_ms: f64) -> HornAction {
        if held {
            if !self.on || self.last_play.is_none_or(|t| now_ms - t >= HORN_REPEAT_MS) {
                self.on = true;
                self.last_play = Some(now_ms);
                return HornAction::Play(HORN_SLICE);
            }
            HornAction::None
        } else if self.on {
            self.on = false;
            self.last_play = None;
            HornAction::Stop
        } else {
            HornAction::None
        }
    }
}

/// Police: the emergency light and siren state set on a player's car copy (from its driver's
/// [`VehStatus::siren_state`]). The game refuses a state the car has no part for (its look may
/// not be fitted yet): it is tried again every [`SirenApply::RETRY_MS`], [`SirenApply::TRIES`]
/// times per change.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SirenApply {
    want: Option<u8>,
    set: Option<u8>,
    tries: u8,
    at_ms: f64,
}

impl SirenApply {
    pub const TRIES: u8 = 5;
    pub const RETRY_MS: f64 = 1000.0;

    /// The state to set now, if any: only from a sender that reads it, when it differs from what
    /// the copy has (a fresh copy has it off).
    pub fn due(&mut self, status: Option<&VehStatus>, now_ms: f64) -> Option<u8> {
        let st = status.filter(|s| s.has(vstat::SIREN_STATE))?;
        let want = st.siren_state.min(5);
        if self.want != Some(want) {
            (self.want, self.tries) = (Some(want), 0);
        }
        if self.set.unwrap_or(0) == want {
            return None;
        }
        if self.tries >= Self::TRIES || (self.tries > 0 && now_ms - self.at_ms < Self::RETRY_MS) {
            return None;
        }
        self.tries += 1;
        self.at_ms = now_ms;
        Some(want)
    }

    /// What the game reads back after `state` was set (`read` == `state`: it took).
    pub fn result(&mut self, state: u8, read: u8) {
        if read == state {
            self.set = Some(state);
        }
    }
}

/// What has been set on a car copy.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CarApplied {
    engine: Edge,
    lights: Edge,
    high_beams: Edge,
    siren: Edge,
    horn: HornRelay,
    damage: Option<[f32; 3]>,
    damage_at: Option<f64>,
    steer: Option<f32>,
    steer_at: Option<f64>,
}

/// What to set on a car copy this frame (None: leave it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CarPlan {
    pub engine: Option<bool>,
    pub lights: Option<bool>,
    pub high_beams: Option<bool>,
    pub siren: Option<bool>,
    pub horn: HornAction,
    /// Engine, body and petrol tank health (0..=1).
    pub damage: Option<[f32; 3]>,
    /// The game's steering angle, as the sender read it.
    pub steer: Option<f32>,
}

impl CarPlan {
    pub const NOTHING: Self =
        Self { engine: None, lights: None, high_beams: None, siren: None, horn: HornAction::None, damage: None, steer: None };
}

/// Damage changes smaller than this are not set again.
pub const DAMAGE_STEP: f32 = 0.02;
pub const DAMAGE_EVERY_MS: f64 = 500.0;
/// Steering changes smaller than this are not set again, unless the wheel is held turned.
pub const STEER_STEP: f32 = 0.002;
/// A turned wheel is set again every frame; a straight one at least this often.
pub const STEER_REFRESH_MS: f64 = 1000.0;

/// What to set on a car copy drawn from the network: switches when they change (engine, lights,
/// high beams, siren), the horn while held, damage on a clear change, steering (wheeled road cars
/// only) when it changes or is held turned. Only what the sender read from the game (its
/// [`VehStatus`] `have` bits); a car without a status record (an older build) gets nothing.
pub fn plan_car(applied: &mut CarApplied, flags: u8, status: Option<&VehStatus>, wheeled: bool, now_ms: f64) -> CarPlan {
    let Some(st) = status else {
        return CarPlan::NOTHING;
    };
    let mut p = CarPlan::NOTHING;
    if st.has(vstat::ENGINE) {
        p.engine = applied.engine.step(flags & vflag::ENGINE_ON != 0);
    }
    if st.has(vstat::LIGHTS) {
        p.lights = applied.lights.step(flags & vflag::LIGHTS != 0);
        p.high_beams = applied.high_beams.step(flags & vflag::HIGH_BEAMS != 0);
    }
    if st.has(vstat::SIREN) {
        p.siren = applied.siren.step(flags & vflag::SIREN != 0);
    }
    // A sender that does not read the horn never holds it: a horn sounding here stops.
    p.horn = applied.horn.step(st.has(vstat::HORN) && flags & vflag::HORN != 0, now_ms);
    if st.has(vstat::DAMAGE) {
        let want = st.damage();
        let changed = applied.damage.is_none_or(|d| d.iter().zip(want).any(|(a, b)| (a - b).abs() >= DAMAGE_STEP));
        let due = applied.damage_at.is_none_or(|t| now_ms - t >= DAMAGE_EVERY_MS);
        if changed && due {
            applied.damage = Some(want);
            applied.damage_at = Some(now_ms);
            p.damage = Some(want);
        }
    }
    if wheeled && st.has(vstat::STEER) && st.steer.is_finite() {
        let want = st.steer;
        let changed = applied.steer.is_none_or(|s| (s - want).abs() >= STEER_STEP);
        let held = want.abs() > 0.01;
        let stale = applied.steer_at.is_none_or(|t| now_ms - t >= STEER_REFRESH_MS);
        if changed || held || stale {
            applied.steer = Some(want);
            applied.steer_at = Some(now_ms);
            p.steer = Some(want);
        }
    }
    p
}

/// What the sender's car reading turns into: the flags and fields of its `VehicleState`, and its
/// status record. `None` fields were not read.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CarReading {
    pub engine_on: Option<bool>,
    /// Headlight and high-beam bytes of the car's light block (`get_veh_engine_comp + 0x278/0x279`),
    /// and the game's 3-bit headlight state (`get_veh_door_lock_comp + 0x60`), raw.
    pub lights: Option<(u8, u8, u8)>,
    pub siren: Option<bool>,
    /// Police: the emergency light and siren state (0-5), door-lock component +0x60 bits 3-5.
    pub siren_state: Option<u8>,
    /// The local player at the wheel is pressing the horn (None: not at its wheel, or not read).
    pub horn: Option<bool>,
    pub steer: Option<f32>,
    /// Engine, body and petrol tank health (0..=1).
    pub damage: Option<[f32; 3]>,
    /// The driver's throttle, brake and handbrake, read from the car's control-input component
    /// (only for the car the local player drives; docs/research/carinput/NOTES.md §7). Sent with
    /// the steering, so only when `steer` was read too.
    pub controls: Option<(f32, f32, bool)>,
}

impl CarReading {
    /// `VehicleState` flags, health and steering, and the status record saying which are real.
    pub fn encode(&self) -> (u8, i16, i8, VehStatus) {
        let mut flags = 0u8;
        let mut st = VehStatus::default();
        if let Some(on) = self.engine_on {
            st.have |= vstat::ENGINE;
            if on {
                flags |= vflag::ENGINE_ON;
            }
        }
        if let Some((head, high, state)) = self.lights {
            st.have |= vstat::LIGHTS;
            st.light_state = state & 7;
            if head != 0 {
                flags |= vflag::LIGHTS;
            }
            if high != 0 {
                flags |= vflag::HIGH_BEAMS;
            }
        }
        if let Some(on) = self.siren {
            st.have |= vstat::SIREN;
            if on {
                flags |= vflag::SIREN;
            }
        }
        if let Some(s) = self.siren_state {
            st.have |= vstat::SIREN_STATE;
            st.siren_state = s.min(5);
        }
        if let Some(on) = self.horn {
            st.have |= vstat::HORN;
            if on {
                flags |= vflag::HORN;
            }
        }
        let mut steering = 0i8;
        if let Some(a) = self.steer.filter(|a| a.is_finite()) {
            st.have |= vstat::STEER;
            st.steer = a;
            steering = tides_coop_proto::steering_to_i8(a);
            if let Some((throttle, brake, handbrake)) = self.controls {
                st.set_inputs(tides_coop_proto::VehInputs { steer: a, throttle, brake, handbrake });
                // The exact steering as read, as before (set_inputs keeps it within ±1).
                st.steer = a;
            }
        }
        let mut health = 1000i16;
        if let Some([engine, body, petrol]) = self.damage {
            st.have |= vstat::DAMAGE;
            st.engine = tides_coop_proto::health_to_u8(engine);
            st.body = tides_coop_proto::health_to_u8(body);
            st.petrol = tides_coop_proto::health_to_u8(petrol);
            health = tides_coop_proto::engine_health_to_i16(engine);
        }
        (flags, health, steering, st)
    }
}

/// What the test player (`coop::start_loopback_test_peer`) acts out on foot, `t` seconds after it
/// joined, so one person can check the receiving side in game. A 30 s round: standing, crouched
/// (5-10 s), falling over (10-13 s), hurt (18-20 s), dead (20-25 s), back (25 s).
pub fn test_player_ped(t: f32) -> (ActionState, PedStatus) {
    let round = (t / 30.0).floor().max(0.0);
    let p = t - round * 30.0;
    let mut a = ActionState::default();
    if (5.0..10.0).contains(&p) {
        a.stance = 1;
    }
    a.ragdolls = (round as u32 + u32::from(p >= 10.0)) as u8;
    if (10.0..13.0).contains(&p) {
        a.flags |= act::RAGDOLL;
    }
    let max = 200.0;
    let health = if (20.0..25.0).contains(&p) {
        a.flags |= act::DEAD;
        0.0
    } else if (18.0..20.0).contains(&p) {
        80.0
    } else {
        max
    };
    (a, PedStatus { health, max_health: max })
}

/// What the test player's car does, `t` seconds after it joined, turning at `steer`: a 20 s round
/// of headlights (2-12 s), high beams (6-9 s), siren (12-15 s), engine off (15-17 s), horn
/// (0-0.6 s and 17-18 s), and engine and body damage growing through the round.
pub fn test_player_car(t: f32, steer: f32) -> CarReading {
    let p = t.max(0.0) % 20.0;
    let on = |a: f32, b: f32| (a..b).contains(&p);
    CarReading {
        engine_on: Some(!on(15.0, 17.0)),
        lights: Some((u8::from(on(2.0, 12.0)), u8::from(on(6.0, 9.0)), 0)),
        siren: Some(on(12.0, 15.0)),
        // The siren state a police car's light bar shows with it (the test car has none: 0 or 1).
        siren_state: Some(u8::from(on(12.0, 15.0))),
        horn: Some(on(0.0, 0.6) || on(17.0, 18.0)),
        steer: Some(steer),
        damage: Some([1.0 - 0.6 * p / 20.0, 1.0 - 0.3 * p / 20.0, 1.0]),
        // A light throttle round its circle, so the copy is driven by its controls
        // (docs/research/carinput) and one person can check that in game.
        controls: Some((0.35, 0.0, false)),
    }
}

/// One line describing a car's switches, for the log (on change only).
pub fn describe_car_switches(flags: u8, st: &VehStatus) -> String {
    let onoff = |b: bool| if b { "on" } else { "off" };
    let mut parts = Vec::new();
    if st.has(vstat::ENGINE) {
        parts.push(format!("engine {}", onoff(flags & vflag::ENGINE_ON != 0)));
    }
    if st.has(vstat::LIGHTS) {
        parts.push(format!(
            "headlights {}, high beams {} (game light state {})",
            onoff(flags & vflag::LIGHTS != 0),
            onoff(flags & vflag::HIGH_BEAMS != 0),
            st.light_state
        ));
    }
    if st.has(vstat::SIREN) {
        parts.push(format!("siren {}", onoff(flags & vflag::SIREN != 0)));
    }
    if st.has(vstat::HORN) {
        parts.push(format!("horn {}", onoff(flags & vflag::HORN != 0)));
    }
    if parts.is_empty() { "nothing read".to_owned() } else { parts.join(", ") }
}

#[cfg(test)]
mod siren_tests {
    use super::*;

    fn st(state: u8) -> VehStatus {
        VehStatus { have: vstat::SIREN_STATE | vstat::SIREN, siren_state: state, ..VehStatus::default() }
    }

    #[test]
    fn siren_state_travels_with_the_car_status() {
        let r = CarReading { siren: Some(true), siren_state: Some(4), ..CarReading::default() };
        let (flags, _, _, status) = r.encode();
        assert!(flags & vflag::SIREN != 0);
        assert!(status.has(vstat::SIREN_STATE));
        assert_eq!(VehStatus::from_bytes(&status.to_bytes()).map(|s| s.siren_state), Some(4));
        let (_, _, _, none) = CarReading { siren: Some(false), ..CarReading::default() }.encode();
        assert!(!none.has(vstat::SIREN_STATE), "not read: not sent as a state");
    }

    #[test]
    fn siren_state_is_set_on_change_and_tried_again_when_refused() {
        let mut a = SirenApply::default();
        // A fresh copy of a car with it off: nothing to do; an older sender: nothing either.
        assert_eq!(a.due(Some(&st(0)), 0.0), None);
        assert_eq!(a.due(Some(&VehStatus { siren_state: 3, ..VehStatus::default() }), 0.0), None);
        assert_eq!(a.due(None, 0.0), None);
        // Turned on: set once; refused (no part yet): again a second later, five times at most.
        assert_eq!(a.due(Some(&st(3)), 100.0), Some(3));
        a.result(3, 1);
        assert_eq!(a.due(Some(&st(3)), 500.0), None, "not before the retry time");
        assert_eq!(a.due(Some(&st(3)), 1100.0), Some(3));
        a.result(3, 3);
        assert_eq!(a.due(Some(&st(3)), 5000.0), None, "it took");
        // Off again: set at once.
        assert_eq!(a.due(Some(&st(0)), 5100.0), Some(0));
        a.result(0, 0);
        assert_eq!(a.due(Some(&st(0)), 9000.0), None);
        // A state the game never takes: given up after the tries.
        let mut b = SirenApply::default();
        let mut n = 0;
        for i in 0..20 {
            if b.due(Some(&st(5)), f64::from(i) * 1000.0).is_some() {
                n += 1;
                b.result(5, 0);
            }
        }
        assert_eq!(n, SirenApply::TRIES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading() -> PedReading {
        PedReading {
            ragdoll: Some(false),
            stance: Some(0),
            swimming: Some(false),
            under_water: Some(false),
            shooting: Some(false),
            shot_timer: false,
            dead: Some(false),
        }
    }

    /// One frame of the sender: flags cleared, as the hook does.
    fn frame(s: &mut PedSender, a: &mut ActionState, r: PedReading) -> Vec<PedEvent> {
        a.flags = 0;
        s.step(&r, a)
    }

    #[test]
    fn the_sender_counts_falls_and_shots_on_rising_edges_and_holds_states() {
        let mut s = PedSender::default();
        let mut a = ActionState::default();
        // First frame: standing, nothing going on. The stance is news once.
        assert_eq!(frame(&mut s, &mut a, reading()), vec![PedEvent::Stance(0)]);
        assert_eq!((a.flags, a.shots, a.ragdolls), (0, 0, 0));
        // Knocked over: one fall, the flag held for as long as the game says.
        assert_eq!(frame(&mut s, &mut a, PedReading { ragdoll: Some(true), ..reading() }), vec![PedEvent::Ragdoll(true)]);
        for _ in 0..10 {
            assert!(frame(&mut s, &mut a, PedReading { ragdoll: Some(true), ..reading() }).is_empty());
            assert_ne!(a.flags & act::RAGDOLL, 0);
        }
        assert_eq!(a.ragdolls, 1);
        assert_eq!(frame(&mut s, &mut a, reading()), vec![PedEvent::Ragdoll(false)]);
        assert_eq!(a.flags & act::RAGDOLL, 0);
        // Shooting: the flag coming on is a shot; full auto moves the weapon timer every shot
        // while the flag stays on; one shot a frame at most.
        frame(&mut s, &mut a, PedReading { shooting: Some(true), shot_timer: true, ..reading() });
        assert_eq!(a.shots, 1);
        assert_ne!(a.flags & act::SHOOTING, 0);
        frame(&mut s, &mut a, PedReading { shooting: Some(true), ..reading() });
        assert_eq!(a.shots, 1, "held, no new shot");
        frame(&mut s, &mut a, PedReading { shooting: Some(true), shot_timer: true, ..reading() });
        assert_eq!(a.shots, 2);
        frame(&mut s, &mut a, reading());
        assert_eq!(a.flags & act::SHOOTING, 0);
        // Without the flag (key missing) the timer alone still counts.
        frame(&mut s, &mut a, PedReading { shooting: None, shot_timer: true, ..reading() });
        assert_eq!(a.shots, 3);
        // Swimming, then under water, then dead, then alive again.
        assert_eq!(frame(&mut s, &mut a, PedReading { swimming: Some(true), ..reading() }), vec![PedEvent::Swimming(true)]);
        assert_eq!(a.flags, act::SWIMMING);
        assert_eq!(
            frame(&mut s, &mut a, PedReading { swimming: Some(true), under_water: Some(true), ..reading() }),
            vec![PedEvent::UnderWater(true)]
        );
        assert_eq!(a.flags, act::SWIMMING | act::UNDER_WATER);
        let ev = frame(&mut s, &mut a, PedReading { dead: Some(true), ..reading() });
        assert_eq!(ev, vec![PedEvent::Swimming(false), PedEvent::UnderWater(false), PedEvent::Died]);
        assert_eq!(a.flags, act::DEAD);
        assert_eq!(frame(&mut s, &mut a, reading()), vec![PedEvent::Alive]);
        // Crouching; a stance out of range is ignored (the last one stands).
        assert_eq!(frame(&mut s, &mut a, PedReading { stance: Some(1), ..reading() }), vec![PedEvent::Stance(1)]);
        assert_eq!(a.stance, 1);
        assert!(frame(&mut s, &mut a, PedReading { stance: Some(9), ..reading() }).is_empty());
        assert_eq!(a.stance, 1);
        // Nothing read: nothing claimed, the counters keep their values.
        let before = a;
        assert!(frame(&mut s, &mut a, PedReading::default()).is_empty());
        assert_eq!((a.flags, a.shots, a.ragdolls, a.stance), (0, before.shots, before.ragdolls, before.stance));
    }

    #[test]
    fn stance_and_ragdoll_come_from_the_raw_fields() {
        assert_eq!(stance_from_loco(0, 1), Some(1), "the target moves first");
        assert_eq!(stance_from_loco(4, 0), Some(0));
        assert_eq!(stance_from_loco(2, 77), Some(2), "a target that is no stance: the current one");
        assert_eq!(stance_from_loco(5, 0xFFFF_FFFF), None);
        assert!(is_ragdoll_state(6));
        assert!(is_ragdoll_state(0x1236), "only the low nibble counts");
        assert!(!is_ragdoll_state(5));
        assert!(!is_ragdoll_state(0x60));
    }

    #[test]
    fn a_copy_that_got_up_too_soon_falls_again_but_not_every_frame() {
        assert!(ragdoll_retrigger(true, Some(false), None));
        assert!(!ragdoll_retrigger(true, Some(false), Some(500.0)));
        assert!(ragdoll_retrigger(true, Some(false), Some(RAGDOLL_RETRIGGER_MS)));
        assert!(!ragdoll_retrigger(true, Some(true), None), "still down");
        assert!(!ragdoll_retrigger(false, Some(false), None), "they got up");
        assert!(!ragdoll_retrigger(true, None, None), "copy state unknown: the fall counter does it");
    }

    #[test]
    fn a_copy_dies_with_its_player_and_is_replaced_when_they_respawn() {
        let mut l = PeerLife::default();
        assert_eq!(l.step(false, Some(false), 0.0), LifeStep::None);
        assert!(!l.holding());
        // They die: the copy is killed once, then left lying.
        assert_eq!(l.step(true, Some(false), 100.0), LifeStep::Kill);
        assert!(l.holding());
        assert_eq!(l.step(true, Some(false), 200.0), LifeStep::None, "not again straight away");
        assert_eq!(l.step(true, Some(true), 300.0), LifeStep::None);
        assert_eq!(l.step(true, Some(true), 9000.0), LifeStep::None, "dead copy: nothing more to do");
        // They respawn: a fresh copy.
        assert_eq!(l.step(false, Some(true), 9100.0), LifeStep::Revive);
        assert_eq!(l.step(false, Some(false), 9200.0), LifeStep::None);
        assert!(!l.holding());
        // A kill that does not take is tried again, then given up on (once).
        let mut l = PeerLife::default();
        assert_eq!(l.step(true, Some(false), 0.0), LifeStep::Kill);
        assert_eq!(l.step(true, Some(false), KILL_RETRY_MS), LifeStep::Kill);
        assert_eq!(l.step(true, Some(false), 2.0 * KILL_RETRY_MS), LifeStep::Kill);
        assert_eq!(l.step(true, Some(false), 3.0 * KILL_RETRY_MS), LifeStep::GiveUp);
        assert_eq!(l.step(true, Some(false), 9.0 * KILL_RETRY_MS), LifeStep::None);
        assert!(l.holding());
        // Alive again: replaced (the copy was "killed"), and everything starts over.
        assert_eq!(l.step(false, Some(false), 10.0 * KILL_RETRY_MS), LifeStep::Revive);
        // A copy that died while its player lives (an explosion here): replaced.
        let mut l = PeerLife::default();
        assert_eq!(l.step(false, Some(true), 0.0), LifeStep::Replace);
        // Copy state unknown: killed and replaced by the player's state alone.
        let mut l = PeerLife::default();
        assert_eq!(l.step(true, None, 0.0), LifeStep::Kill);
        assert_eq!(l.step(false, None, 50.0), LifeStep::Revive);
    }

    #[test]
    fn health_is_mirrored_on_clear_changes_at_most_once_a_second() {
        let mut h = PeerHealth::default();
        assert_eq!(h.step(1.0, 0.0), Some(1.0));
        assert_eq!(h.step(0.98, 2000.0), None, "small change");
        assert_eq!(h.step(0.5, 2100.0), Some(0.5));
        assert_eq!(h.step(0.2, 2500.0), None, "too soon");
        assert_eq!(h.step(0.2, 3100.0), Some(0.2));
        assert_eq!(h.step(0.0, 9000.0), None, "dead is the life rules' business");
        assert_eq!(h.step(f32::NAN, 9000.0), None);
        assert_eq!(h.step(3.0, 9000.0), Some(1.0), "capped");
    }

    #[test]
    fn switches_are_set_only_when_they_change() {
        let mut e = Edge::default();
        assert_eq!(e.step(false), Some(false), "the first time sets it");
        assert_eq!(e.step(false), None);
        assert_eq!(e.step(true), Some(true));
        assert_eq!(e.step(true), None);
        assert_eq!(e.step(false), Some(false));
    }

    #[test]
    fn the_horn_sounds_in_slices_while_held_and_stops_on_release() {
        let mut h = HornRelay::default();
        assert_eq!(h.step(false, 0.0), HornAction::None);
        assert_eq!(h.step(true, 10.0), HornAction::Play(HORN_SLICE));
        assert_eq!(h.step(true, 100.0), HornAction::None);
        assert_eq!(h.step(true, 10.0 + HORN_REPEAT_MS), HornAction::Play(HORN_SLICE));
        assert_eq!(h.step(false, 300.0), HornAction::Stop);
        assert_eq!(h.step(false, 400.0), HornAction::None);
        assert_eq!(h.step(true, 410.0), HornAction::Play(HORN_SLICE), "a new press sounds at once");
    }

    fn status(have: u8) -> VehStatus {
        VehStatus { have, steer: 0.0, ..VehStatus::default() }
    }

    #[test]
    fn a_car_copy_gets_only_what_was_read_and_only_on_change() {
        let mut ap = CarApplied::default();
        // An older build's car (no status): nothing, whatever its flags claim.
        assert_eq!(plan_car(&mut ap, vflag::ENGINE_ON | vflag::LIGHTS, None, true, 0.0), CarPlan::NOTHING);
        // Engine and lights read: set the first time, then only on a change.
        let st = status(vstat::ENGINE | vstat::LIGHTS);
        let p = plan_car(&mut ap, vflag::ENGINE_ON, Some(&st), true, 0.0);
        assert_eq!((p.engine, p.lights, p.high_beams, p.siren), (Some(true), Some(false), Some(false), None));
        assert_eq!(plan_car(&mut ap, vflag::ENGINE_ON, Some(&st), true, 50.0), CarPlan::NOTHING);
        let p = plan_car(&mut ap, vflag::ENGINE_ON | vflag::LIGHTS | vflag::HIGH_BEAMS, Some(&st), true, 100.0);
        assert_eq!((p.engine, p.lights, p.high_beams), (None, Some(true), Some(true)));
        // Siren: its own bit.
        let st = status(vstat::ENGINE | vstat::LIGHTS | vstat::SIREN);
        let p = plan_car(&mut ap, vflag::ENGINE_ON | vflag::LIGHTS | vflag::HIGH_BEAMS | vflag::SIREN, Some(&st), true, 150.0);
        assert_eq!((p.siren, p.lights), (Some(true), None));
        // Horn: played while held, stopped on release; a sender that cannot read it never holds it.
        let st = status(vstat::HORN);
        assert_eq!(plan_car(&mut ap, vflag::HORN, Some(&st), true, 200.0).horn, HornAction::Play(HORN_SLICE));
        assert_eq!(plan_car(&mut ap, vflag::HORN, Some(&status(0)), true, 260.0).horn, HornAction::Stop);
    }

    #[test]
    fn damage_and_steering_follow_clear_changes() {
        let mut ap = CarApplied::default();
        let mut st = VehStatus { have: vstat::DAMAGE | vstat::STEER, steer: 0.0, ..VehStatus::default() };
        let p = plan_car(&mut ap, 0, Some(&st), true, 0.0);
        assert_eq!(p.damage, Some([1.0, 1.0, 1.0]));
        assert_eq!(p.steer, Some(0.0), "the first time sets it");
        // Straight wheel, same damage: nothing until the refresh.
        let p = plan_car(&mut ap, 0, Some(&st), true, 100.0);
        assert_eq!((p.damage, p.steer), (None, None));
        assert_eq!(plan_car(&mut ap, 0, Some(&st), true, STEER_REFRESH_MS).steer, Some(0.0));
        // A crash: set, but not again within half a second.
        st.engine = tides_coop_proto::health_to_u8(0.4);
        let p = plan_car(&mut ap, 0, Some(&st), true, 1100.0);
        assert!(p.damage.is_some_and(|d| (d[0] - 0.4).abs() < 0.01));
        st.engine = tides_coop_proto::health_to_u8(0.1);
        assert_eq!(plan_car(&mut ap, 0, Some(&st), true, 1200.0).damage, None);
        assert!(plan_car(&mut ap, 0, Some(&st), true, 1700.0).damage.is_some());
        // A turned wheel is held every frame; boats and helicopters are never steered.
        st.steer = -0.45;
        assert_eq!(plan_car(&mut ap, 0, Some(&st), true, 1800.0).steer, Some(-0.45));
        assert_eq!(plan_car(&mut ap, 0, Some(&st), true, 1816.0).steer, Some(-0.45));
        let mut boat = CarApplied::default();
        assert_eq!(plan_car(&mut boat, 0, Some(&st), false, 0.0).steer, None);
        // Not read: not set.
        let mut ap = CarApplied::default();
        let p = plan_car(&mut ap, 0, Some(&status(vstat::ENGINE)), true, 0.0);
        assert_eq!((p.damage, p.steer), (None, None));
    }

    #[test]
    fn a_car_reading_becomes_flags_fields_and_a_status_saying_what_is_real() {
        let r = CarReading {
            engine_on: Some(true),
            lights: Some((1, 0, 5)),
            siren: Some(true),
            siren_state: None,
            horn: Some(false),
            steer: Some(0.3),
            damage: Some([0.5, 0.25, 1.0]),
            controls: None,
        };
        let (flags, health, steering, st) = r.encode();
        assert_eq!(flags, vflag::ENGINE_ON | vflag::LIGHTS | vflag::SIREN);
        assert_eq!(st.inputs(), None, "no controls read: none sent");
        assert_eq!((health, steering), (500, 38));
        assert_eq!(st.have, vstat::ENGINE | vstat::LIGHTS | vstat::SIREN | vstat::HORN | vstat::STEER | vstat::DAMAGE);
        assert_eq!((st.steer, st.light_state, st.engine, st.body, st.petrol), (0.3, 5, 128, 64, 255));
        assert_eq!(describe_car_switches(flags, &st), "engine on, headlights on, high beams off (game light state 5), siren on, horn off");
        // Nothing read: no flags, defaults, and a status that says so.
        let (flags, health, steering, st) = CarReading::default().encode();
        assert_eq!((flags, health, steering, st.have), (0, 1000, 0, 0));
        assert_eq!(describe_car_switches(flags, &st), "nothing read");
        // High beams on their own bit; the raw state keeps its 3 bits only.
        let (flags, _, _, st) = CarReading { lights: Some((0, 1, 0xFF)), ..CarReading::default() }.encode();
        assert_eq!((flags, st.light_state), (vflag::HIGH_BEAMS, 7));
        // What the sender encodes, the receiver plans from.
        let mut ap = CarApplied::default();
        let (flags, _, _, st) = r.encode();
        let p = plan_car(&mut ap, flags, Some(&st), true, 0.0);
        assert_eq!((p.engine, p.lights, p.siren, p.steer), (Some(true), Some(true), Some(true), Some(0.3)));
        assert!(p.damage.is_some_and(|d| (d[1] - 0.25).abs() < 0.01));
    }

    #[test]
    fn the_drivers_controls_are_sent_with_the_steering_only() {
        // At the wheel: throttle, brake and handbrake go with the exact steering.
        let r = CarReading { steer: Some(-1.25), controls: Some((0.6, 0.2, true)), ..CarReading::default() };
        let (_, _, steering, st) = r.encode();
        assert_eq!(steering, -127);
        assert_eq!(st.have, vstat::STEER | vstat::INPUTS);
        assert_eq!(st.steer, -1.25, "the steering as read, as before");
        let back = VehStatus::from_bytes(&st.to_bytes()).unwrap().inputs().unwrap();
        assert_eq!((back.steer, back.handbrake), (-1.0, true), "a copy is steered within full lock");
        assert!((back.throttle - 0.6).abs() < 0.005 && (back.brake - 0.2).abs() < 0.003, "{back:?}");
        // Controls read but no steering (its key missing): none sent, so a copy is never driven
        // straight by mistake.
        let (_, _, _, st) = CarReading { controls: Some((1.0, 0.0, false)), ..CarReading::default() }.encode();
        assert_eq!((st.have, st.inputs()), (0, None));
        // The test player drives its round with them.
        assert!(test_player_car(3.0, 0.3).encode().3.inputs().is_some());
    }

    #[test]
    fn the_test_player_acts_out_a_round_the_receiver_follows() {
        let (a, h) = test_player_ped(1.0);
        assert_eq!((a.flags, a.stance, a.ragdolls, h.fraction()), (0, 0, 0, Some(1.0)));
        assert_eq!(test_player_ped(6.0).0.stance, 1);
        let (a, _) = test_player_ped(11.0);
        assert_eq!((a.flags, a.ragdolls), (act::RAGDOLL, 1));
        assert_eq!(test_player_ped(19.0).1.fraction(), Some(0.4));
        let (a, h) = test_player_ped(21.0);
        assert_eq!((a.flags, h.health), (act::DEAD, 0.0));
        // Next round: one more fall counted.
        assert_eq!(test_player_ped(41.0).0.ragdolls, 2);
        // The receiver kills the copy at 20 s and replaces it at 25 s.
        let mut life = PeerLife::default();
        let mut steps = Vec::new();
        for i in 0..600 {
            let t = i as f32 * 0.05;
            let (a, _) = test_player_ped(t);
            let s = life.step(a.flags & act::DEAD != 0, None, f64::from(t) * 1000.0);
            if s != LifeStep::None {
                steps.push((t.round() as i32, s));
            }
        }
        assert_eq!(steps, vec![(20, LifeStep::Kill), (22, LifeStep::Kill), (24, LifeStep::Kill), (25, LifeStep::Revive)]);
        // The car: switches come and go, every part read.
        let (flags, health, steering, st) = test_player_car(7.0, 0.3).encode();
        assert_eq!(flags, vflag::ENGINE_ON | vflag::LIGHTS | vflag::HIGH_BEAMS);
        assert_eq!(steering, 38);
        assert!(health < 1000 && health > 700);
        assert_eq!(st.have, vstat::ENGINE | vstat::LIGHTS | vstat::SIREN | vstat::HORN | vstat::STEER | vstat::DAMAGE | vstat::SIREN_STATE | vstat::INPUTS);
        assert_eq!(st.siren_state, 0);
        // Its controls: a light throttle round the circle (a copy is driven by them).
        let i = st.inputs().unwrap();
        assert!((i.steer - 0.3).abs() < 1e-6 && (i.throttle - 0.35).abs() < 0.005 && i.brake == 0.0 && !i.handbrake, "{i:?}");
        assert_eq!(test_player_car(13.0, 0.0).encode().0, vflag::ENGINE_ON | vflag::SIREN);
        assert_eq!(test_player_car(13.0, 0.0).encode().3.siren_state, 1, "the siren state goes with the siren");
        assert_eq!(test_player_car(16.0, 0.0).encode().0, 0, "engine off");
        assert_eq!(test_player_car(17.5, 0.0).encode().0, vflag::ENGINE_ON | vflag::HORN);
    }
}
