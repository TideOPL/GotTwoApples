// SPDX-License-Identifier: GPL-3.0-or-later
//! What to send about the local player and their car, and what to do to the copies of other
//! players and their cars, worked out from game readings (docs/research/sync-state/NOTES.md).
//! Nothing here touches the game: `hook.rs` reads the game into [`PedReading`] and car states,
//! and calls the game's setters for what [`plan_car`], [`PeerLife`], [`PeerHealth`] and
//! [`ragdoll_retrigger`] say. Times are milliseconds on any steady clock.

use gottwoapples_coop_proto::{ActionExtra, ActionState, PedStatus, VehRadio, VehStatus, act, aextra, climb_kind, vflag, vstat};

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
            steering = gottwoapples_coop_proto::steering_to_i8(a);
            if let Some((throttle, brake, handbrake)) = self.controls {
                st.set_inputs(gottwoapples_coop_proto::VehInputs { steer: a, throttle, brake, handbrake });
                // The exact steering as read, as before (set_inputs keeps it within ±1).
                st.steer = a;
            }
        }
        let mut health = 1000i16;
        if let Some([engine, body, petrol]) = self.damage {
            st.have |= vstat::DAMAGE;
            st.engine = gottwoapples_coop_proto::health_to_u8(engine);
            st.body = gottwoapples_coop_proto::health_to_u8(body);
            st.petrol = gottwoapples_coop_proto::health_to_u8(petrol);
            health = gottwoapples_coop_proto::engine_health_to_i16(engine);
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

// ---- Co-op car radio sync (docs/research/radio/NOTES.md) ------------------------------------

/// `joaat("OFF")` — GTA VI's "radio off" station hash.
pub const HASH_RADIO_OFF: u32 = 0x077E_9145;
/// Periodic emitter re-verification interval (ms), in case ambient spawns or exit logic reset it.
pub const RADIO_REVERIFY_MS: f64 = 2000.0;
/// Grace window after leaving a friend's copy car as passenger where any emitter reset is
/// restored immediately (ms).
pub const RADIO_POST_EXIT_MS: f64 = 750.0;
/// Maximum distance (m) at which a non-seated friend's car can claim station track authority.
pub const RADIO_AUDIBLE_RANGE_M: f32 = 35.0;
/// Drift threshold (s) before seeking on the same song.
pub const RADIO_SEEK_THRESHOLD_S: f64 = 2.0;
/// Minimum interval (ms) between seeks on the same station.
pub const RADIO_SEEK_COOLDOWN_MS: f64 = 4000.0;
/// Minimum interval (ms) after forcing a track on a station (buffering/streaming debounce).
pub const RADIO_FORCE_COOLDOWN_MS: f64 = 3000.0;
/// Do not seek when within this many seconds of the end of the current track.
pub const RADIO_NEAR_END_GUARD_S: f64 = 2.0;
/// Upper bound (ms) on latency compensation applied to `sent_server_ms`.
pub const RADIO_MAX_LATENCY_COMP_MS: i32 = 5000;

/// Emitter-level action to apply to a friend's `Role::Draw` copy car.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioEmitterAction {
    None,
    TurnOff,
    TuneOn(u32),
}

/// Per-copy-car radio emitter apply state (edge-triggered with periodic re-verify and exit
/// recovery so we never mutate the emitter every frame).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RadioApply {
    pub applied_enabled: Option<bool>,
    pub applied_station: u32,
    pub last_apply_ms: Option<f64>,
    pub was_passenger: bool,
    pub post_exit_until_ms: f64,
}

impl RadioApply {
    /// Clears cached apply state (e.g. when `[coop] sync_radio` is re-enabled) so the next
    /// snapshot immediately re-syncs.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Decides whether to push a priority-4 radio override onto this copy car's emitter.
    pub fn plan_emitter(
        &mut self,
        desired: &VehRadio,
        local_enabled: bool,
        local_station: u32,
        is_passenger_now: bool,
        now_ms: f64,
    ) -> RadioEmitterAction {
        let want_on = desired.enabled() && desired.station_hash != 0 && desired.station_hash != HASH_RADIO_OFF;
        let want_station = if want_on { desired.station_hash } else { 0 };
        let exited_passenger = self.was_passenger && !is_passenger_now;
        self.was_passenger = is_passenger_now;
        if exited_passenger {
            self.post_exit_until_ms = now_ms + RADIO_POST_EXIT_MS;
        }
        let mismatch = (want_on != local_enabled) || (want_on && want_station != local_station);
        let desired_changed = self.applied_enabled != Some(want_on) || (want_on && self.applied_station != want_station);
        let in_post_exit = now_ms <= self.post_exit_until_ms;
        let reverify_due = self.last_apply_ms.is_none_or(|t| now_ms - t >= RADIO_REVERIFY_MS);

        if !mismatch {
            self.applied_enabled = Some(want_on);
            self.applied_station = want_station;
            return RadioEmitterAction::None;
        }
        if desired_changed || exited_passenger || in_post_exit || reverify_due {
            self.applied_enabled = Some(want_on);
            self.applied_station = want_station;
            self.last_apply_ms = Some(now_ms);
            return if want_on {
                RadioEmitterAction::TuneOn(want_station)
            } else {
                RadioEmitterAction::TurnOff
            };
        }
        RadioEmitterAction::None
    }
}

/// Candidate `Role::Draw` car competing for track/position authority on a shared station.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RadioStationCandidate {
    pub vehicle_id: u16,
    pub entity: u64,
    pub station_hash: u32,
    pub radio: VehRadio,
    pub dist_m: f32,
    pub local_passenger: bool,
}

/// Selects at most one winning `Role::Draw` car per `station_hash` to drive track/position sync:
/// 1. Never hijacks a station the local player is actively driving with (`local_driver_station`).
/// 2. A copy car the local player sits in as passenger always wins for its station.
/// 3. Otherwise the nearest audible copy car within [`RADIO_AUDIBLE_RANGE_M`] (35 m) wins.
pub fn pick_station_authority(
    candidates: &[RadioStationCandidate],
    local_driver_station: Option<u32>,
) -> Vec<RadioStationCandidate> {
    let mut winners: Vec<RadioStationCandidate> = Vec::new();
    for &c in candidates {
        if !c.radio.enabled()
            || !c.radio.has_track()
            || c.station_hash == 0
            || c.station_hash == HASH_RADIO_OFF
            || c.radio.track_sound_hash == 0
            || c.radio.track_list_hash == 0
        {
            continue;
        }
        if local_driver_station == Some(c.station_hash) {
            continue;
        }
        if !c.local_passenger && (!c.dist_m.is_finite() || c.dist_m > RADIO_AUDIBLE_RANGE_M) {
            continue;
        }
        match winners.iter_mut().find(|w| w.station_hash == c.station_hash) {
            None => winners.push(c),
            Some(w) => {
                let c_beats_w = (c.local_passenger && !w.local_passenger)
                    || (c.local_passenger == w.local_passenger && c.dist_m < w.dist_m);
                if c_beats_w {
                    *w = c;
                }
            }
        }
    }
    winners
}

/// Per-station track force / seek hysteresis state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RadioTrackState {
    pub last_track_sound: u32,
    pub last_track_force_ms: Option<f64>,
    pub last_seek_ms: Option<f64>,
}

/// Track-level action to apply to a winning `audRadioStation*`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RadioTrackAction {
    None,
    ForceTrack { list_hash: u32, sound_hash: u32, target_s: f64 },
    Seek { target_s: f64, drift_s: f64 },
}

/// Latency-compensated playback position (seconds) from a received [`VehRadio`].
pub fn compute_target_s(remote: &VehRadio, server_clock_ms: u32) -> f64 {
    let latency_ms = (server_clock_ms.wrapping_sub(remote.sent_server_ms) as i32).clamp(0, RADIO_MAX_LATENCY_COMP_MS);
    (f64::from(remote.track_time_ms) + f64::from(latency_ms)) / 1000.0
}

/// Decides whether to force a different song or seek on the current song for a shared station,
/// enforcing hysteresis, cooldowns, retune deferral, and the near-end guard.
///
/// `local_track` is `Some((local_sound_hash, local_time_s, local_dur_s))` if a music track is
/// currently active on the local station, or `None` during DJ talk / commercials / silence.
pub fn plan_track_sync(
    state: &mut RadioTrackState,
    remote: &VehRadio,
    server_clock_ms: u32,
    local_track: Option<(u32, f64, f64)>,
    retuning: bool,
    now_ms: f64,
) -> RadioTrackAction {
    if retuning
        || !remote.enabled()
        || !remote.has_track()
        || remote.track_sound_hash == 0
        || remote.track_list_hash == 0
    {
        return RadioTrackAction::None;
    }
    let target_s = compute_target_s(remote, server_clock_ms).max(0.0);
    if let Some((local_sound, local_s, dur_s)) = local_track
        && local_sound == remote.track_sound_hash
    {
        if dur_s > 0.0 && target_s >= dur_s - RADIO_NEAR_END_GUARD_S {
            return RadioTrackAction::None;
        }
        let clamped_target = if dur_s > 0.5 { target_s.clamp(0.0, dur_s - 0.5) } else { target_s };
        let drift_s = clamped_target - local_s;
        if drift_s.abs() <= RADIO_SEEK_THRESHOLD_S {
            return RadioTrackAction::None;
        }
        let seek_ready = state.last_seek_ms.is_none_or(|t| now_ms - t >= RADIO_SEEK_COOLDOWN_MS);
        let force_ready = state.last_track_force_ms.is_none_or(|t| now_ms - t >= RADIO_FORCE_COOLDOWN_MS);
        if seek_ready && force_ready {
            state.last_seek_ms = Some(now_ms);
            return RadioTrackAction::Seek { target_s: clamped_target, drift_s };
        }
        return RadioTrackAction::None;
    }

    let force_ready = state.last_track_force_ms.is_none_or(|t| now_ms - t >= RADIO_FORCE_COOLDOWN_MS);
    if force_ready {
        state.last_track_force_ms = Some(now_ms);
        state.last_seek_ms = Some(now_ms);
        state.last_track_sound = remote.track_sound_hash;
        return RadioTrackAction::ForceTrack {
            list_hash: remote.track_list_hash,
            sound_hash: remote.track_sound_hash,
            target_s,
        };
    }
    RadioTrackAction::None
}

// ---- Co-op on-foot aiming, firing & jump/vault/climb (docs/research/loco2/NOTES.md Phases 2-4) --

/// GTA VI Xbox 1.0.2.1 human unarmed weapon hash (`rvas.weapon_unarmed_human`).
pub const UNARMED_HUMAN_HASH: u32 = 0x5595_784F;

/// Normalizes a weapon hash so `0` and the game's human-unarmed hash (`0x5595784F`) both map to `0`.
#[inline]
pub fn normalize_weapon_hash(hash: u32, unarmed_hash: u32) -> u32 {
    let u = if unarmed_hash != 0 { unarmed_hash } else { UNARMED_HUMAN_HASH };
    if hash == 0 || hash == u { 0 } else { hash }
}

// ---- Phase 3: Sender shot counter + receiver bullet batch planner ----------------------------

/// Result of one frame of [`ShotCounter::step`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShotCount {
    pub total: u16,
    pub from_ammo: u16,
    pub from_fallback: u16,
}

/// Sender-side per-frame shot counter combining ammo decrement (primary, rock-solid for full-auto,
/// bursts, shotguns, and semi-auto) with `CWeapon` cooldown timer and `PED::IS_PED_SHOOTING` rising
/// edge (fallback for infinite-ammo/infinite-clip or missing ammo RVAs), with 1-frame stagger
/// deduplication so a single shot is never counted twice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShotCounter {
    last_weapon: u32,
    last_ammo: Option<i32>,
    was_shooting: bool,
    /// Suppresses fallback triggers for 1-2 frames right after an ammo drop counted a shot.
    ammo_suppress: u8,
    /// Pending fallback credit if `shot_timer`/`is_shooting` fired 1-2 frames before ammo updated.
    fallback_credit: u16,
    fallback_credit_ttl: u8,
}

impl ShotCounter {
    /// Maximum shots credited from a single frame's ammo delta (caps packet/hitch bursts).
    pub const MAX_AMMO_DELTA: i32 = 4;

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn step(&mut self, weapon_hash: u32, ammo: Option<i32>, shot_timer: bool, is_shooting: bool) -> ShotCount {
        if weapon_hash == 0 {
            self.reset();
            return ShotCount::default();
        }
        if self.ammo_suppress > 0 {
            self.ammo_suppress -= 1;
        }
        if self.fallback_credit_ttl > 0 {
            self.fallback_credit_ttl -= 1;
            if self.fallback_credit_ttl == 0 {
                self.fallback_credit = 0;
            }
        }
        // Weapon switch: baseline ammo & shooting state without emitting a phantom burst.
        if weapon_hash != self.last_weapon {
            self.last_weapon = weapon_hash;
            self.last_ammo = ammo;
            self.was_shooting = is_shooting;
            self.ammo_suppress = 0;
            self.fallback_credit = 0;
            self.fallback_credit_ttl = 0;
            return ShotCount::default();
        }

        let shooting_edge = is_shooting && !self.was_shooting;
        self.was_shooting = is_shooting;

        let mut ammo_delta = 0u16;
        if let Some(cur) = ammo {
            if let Some(prev) = self.last_ammo
                && cur >= 0
                && prev > cur
            {
                ammo_delta = (prev - cur).clamp(1, Self::MAX_AMMO_DELTA) as u16;
            }
            self.last_ammo = Some(cur);
        } else {
            self.last_ammo = None;
        }

        if ammo_delta > 0 {
            let used_credit = ammo_delta.min(self.fallback_credit);
            self.fallback_credit -= used_credit;
            let net = ammo_delta - used_credit;
            self.ammo_suppress = 2;
            return ShotCount { total: net, from_ammo: net, from_fallback: 0 };
        }

        if self.ammo_suppress == 0 && (shot_timer || shooting_edge) {
            if ammo.is_some() {
                self.fallback_credit = self.fallback_credit.saturating_add(1).min(Self::MAX_AMMO_DELTA as u16);
                self.fallback_credit_ttl = 2;
            }
            return ShotCount { total: 1, from_ammo: 0, from_fallback: 1 };
        }

        ShotCount::default()
    }
}

/// Drops bursts larger than this (reconnect/stall) while still advancing `last_shots`.
pub const MAX_SHOT_BURST_DROP: u16 = 8;
/// Maximum mirrored bullets spawned per peer per frame.
pub const MAX_SHOTS_PER_FRAME: u16 = 4;
/// Ignore shot bursts from states older than this (s).
pub const MAX_SHOT_AGE_S: f32 = 1.0;
/// Minimum bullet segment length (m); shorter segments extend to [`EXTENDED_BULLET_LEN_M`].
pub const MIN_BULLET_LEN_M: f32 = 1.0;
pub const EXTENDED_BULLET_LEN_M: f32 = 20.0;
/// Forward offset from the held weapon entity so the bullet clears the copy's capsule.
pub const WEAPON_MUZZLE_OFFSET_M: f32 = 0.35;
/// Fallback muzzle origin relative to copy ped when weapon entity cannot be read.
pub const FALLBACK_MUZZLE_UP_M: f32 = 0.45;
pub const FALLBACK_MUZZLE_FWD_M: f32 = 0.80;
/// Reject weapon entity coords farther than this (m) from the copy ped.
pub const MAX_MUZZLE_PED_DIST_M: f32 = 3.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShotBatch {
    pub spawn: u16,
    pub dropped: u16,
}

/// Decides how many mirrored bullets (`damage = 0`) to spawn for a remote peer this frame.
pub fn plan_peer_shots(prev_shots: u16, cur_shots: u16, state_age_s: f32, armed: bool) -> ShotBatch {
    let delta = cur_shots.wrapping_sub(prev_shots);
    if delta == 0 {
        return ShotBatch::default();
    }
    if !armed || !state_age_s.is_finite() || state_age_s > MAX_SHOT_AGE_S || delta > MAX_SHOT_BURST_DROP {
        return ShotBatch { spawn: 0, dropped: delta };
    }
    let spawn = delta.min(MAX_SHOTS_PER_FRAME);
    ShotBatch { spawn, dropped: delta - spawn }
}

/// Computes `(start, end, used_weapon_entity)` for `MISC::SHOOT_SINGLE_BULLET_BETWEEN_COORDS`.
/// Returns `None` if coordinates are non-finite.
pub fn compute_bullet_segment(
    muzzle_opt: Option<[f32; 3]>,
    copy_pos: [f32; 3],
    copy_up: [f32; 3],
    copy_fwd: [f32; 2],
    aim_at: [f32; 3],
) -> Option<([f32; 3], [f32; 3], bool)> {
    if !copy_pos.iter().all(|v| v.is_finite())
        || !copy_up.iter().all(|v| v.is_finite())
        || !aim_at.iter().all(|v| v.is_finite())
    {
        return None;
    }
    let valid_muzzle = muzzle_opt.filter(|m| {
        m.iter().all(|v| v.is_finite())
            && ((m[0] - copy_pos[0]).powi(2) + (m[1] - copy_pos[1]).powi(2) + (m[2] - copy_pos[2]).powi(2)).sqrt()
                <= MAX_MUZZLE_PED_DIST_M
    });
    let fallback_dir = {
        let len = copy_fwd[0].hypot(copy_fwd[1]);
        if len > 1e-4 { [copy_fwd[0] / len, copy_fwd[1] / len, 0.0] } else { [0.0, 1.0, 0.0] }
    };
    let (start, dir, used_wep) = if let Some(wep) = valid_muzzle {
        let dx = aim_at[0] - wep[0];
        let dy = aim_at[1] - wep[1];
        let dz = aim_at[2] - wep[2];
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        let dir = if len > 1e-3 { [dx / len, dy / len, dz / len] } else { fallback_dir };
        let start = [
            wep[0] + dir[0] * WEAPON_MUZZLE_OFFSET_M,
            wep[1] + dir[1] * WEAPON_MUZZLE_OFFSET_M,
            wep[2] + dir[2] * WEAPON_MUZZLE_OFFSET_M,
        ];
        (start, dir, true)
    } else {
        let base = [
            copy_pos[0] + copy_up[0] * FALLBACK_MUZZLE_UP_M,
            copy_pos[1] + copy_up[1] * FALLBACK_MUZZLE_UP_M,
            copy_pos[2] + copy_up[2] * FALLBACK_MUZZLE_UP_M,
        ];
        let dx = aim_at[0] - base[0];
        let dy = aim_at[1] - base[1];
        let dz = aim_at[2] - base[2];
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        let dir = if len > 1e-3 { [dx / len, dy / len, dz / len] } else { fallback_dir };
        let start = [
            base[0] + dir[0] * FALLBACK_MUZZLE_FWD_M,
            base[1] + dir[1] * FALLBACK_MUZZLE_FWD_M,
            base[2] + dir[2] * FALLBACK_MUZZLE_FWD_M,
        ];
        (start, dir, false)
    };
    let seg_len = ((aim_at[0] - start[0]).powi(2) + (aim_at[1] - start[1]).powi(2) + (aim_at[2] - start[2]).powi(2)).sqrt();
    let end = if seg_len < MIN_BULLET_LEN_M {
        [
            start[0] + dir[0] * EXTENDED_BULLET_LEN_M,
            start[1] + dir[1] * EXTENDED_BULLET_LEN_M,
            start[2] + dir[2] * EXTENDED_BULLET_LEN_M,
        ]
    } else {
        aim_at
    };
    Some((start, end, used_wep))
}

// ---- Phase 2: Aiming state machine (standing + moving aim via cmd 0x54) ----------------------

/// Verified `GET_SCRIPT_TASK_STATUS` command ID for `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` (`0x044E65E0`).
pub const CMD_ID_GO_WHILE_AIMING: u32 = 0x54;
/// Frames to keep aiming after `act::AIMING` drops (~200 ms at 60 FPS) to avoid stance flicker.
pub const AIM_RELEASE_GRACE_FRAMES: u8 = 12;
/// Milliseconds to hold aim pose after a hip-fire shot so the copy raises its gun toward target.
pub const AIM_FIRE_HOLD_MS: f64 = 350.0;
/// Minimum frames between normal aim-task renewals (~100 ms) to avoid task-restart twitch.
pub const AIM_RENEW_MIN_FRAMES: u64 = 6;
/// Minimum frames before checking `GET_SCRIPT_TASK_STATUS` or re-issuing on task end.
pub const AIM_STATUS_MIN_AGE_FRAMES: u64 = 2;
/// Cosine threshold (~20 deg) for aim direction change renewal.
pub const AIM_DIR_COS_THRESH: f32 = 0.94;
/// Cosine threshold (~25 deg) for strafe/move direction change renewal.
pub const AIM_MOVE_DIR_COS_THRESH: f32 = 0.906;
/// Below this flat speed (m/s), aim uses standing pose (`move_blend = 0.0`).
pub const AIM_STAND_SPEED_MPS: f32 = 0.35;
/// Above this flat speed (m/s), moving aim uses run blend (`2.0`) instead of walk (`1.0`).
pub const AIM_RUN_SPEED_MPS: f32 = 2.4;
/// Sender camera raycast throttle (every 3 frames while aiming) and max range (120 m).
pub const AIM_RAYCAST_INTERVAL_FRAMES: u64 = 3;
pub const AIM_RAYCAST_MAX_DIST_M: f32 = 120.0;
pub const AIM_RAYCAST_START_OFFSET_M: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AimInput {
    pub frame: u64,
    pub now_ms: f64,
    pub enabled: bool,
    pub on_foot: bool,
    pub armed: bool,
    /// True while ragdolling, punching, or in jump/climb/fall air mode.
    pub blocked: bool,
    pub remote_aiming: bool,
    pub just_fired: bool,
    pub here: [f32; 3],
    pub target_pos: [f32; 3],
    pub vel: [f32; 3],
    pub aim_at: [f32; 3],
    /// `GET_SCRIPT_TASK_STATUS(&h, 0x54) >= 3` when active.
    pub task_ended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AimAction {
    None,
    Hold,
    Issue {
        go_coord: [f32; 3],
        aim_coord: [f32; 3],
        move_blend: f32,
        target_speed_mps: f32,
    },
    /// Exited aiming cleanly back to walking: call `CLEAR_PED_TASKS_ADVANCED(&h, 0, 1, 0, 0)` once.
    ClearToWalk,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AimPlan {
    pub action: AimAction,
    /// True while aiming owns the ped's primary task (walker skips go-straight & turns).
    pub active: bool,
    /// Live target speed (m/s) to apply while aiming (`None` when not aiming).
    pub live_speed_mps: Option<f32>,
    pub standing: bool,
    pub status_restart: bool,
}

/// Per-copy receiver state machine driving `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` (cmd `0x54`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AimStateMachine {
    active: bool,
    grace_left: u8,
    fire_hold_until_ms: f64,
    last_issue_frame: u64,
    last_aim_dir: [f32; 3],
    last_move_dir: [f32; 2],
    last_move_class: u8,
    stand_nudge: bool,
}

impl AimStateMachine {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// True when `hook.rs` should query `GET_SCRIPT_TASK_STATUS(&h, 0x54)`.
    pub fn needs_status_check(&self, frame: u64) -> bool {
        self.active && frame.saturating_sub(self.last_issue_frame) >= AIM_STATUS_MIN_AGE_FRAMES
    }

    pub fn step(&mut self, i: &AimInput) -> AimPlan {
        let in_grace = if i.remote_aiming {
            self.grace_left = AIM_RELEASE_GRACE_FRAMES;
            true
        } else if self.grace_left > 0 {
            self.grace_left -= 1;
            true
        } else {
            false
        };
        if i.just_fired && i.armed && i.on_foot && !i.blocked {
            self.fire_hold_until_ms = i.now_ms + AIM_FIRE_HOLD_MS;
        }

        let want_aim = i.enabled
            && i.on_foot
            && i.armed
            && !i.blocked
            && (in_grace || i.now_ms < self.fire_hold_until_ms)
            && i.aim_at.iter().all(|v| v.is_finite());

        if !want_aim {
            let was = self.active;
            self.active = false;
            self.stand_nudge = false;
            if !i.on_foot || i.blocked || !i.enabled {
                self.grace_left = 0;
                self.fire_hold_until_ms = 0.0;
            }
            // Only clear tasks when handing cleanly back to walking (never wipe a jump/ragdoll task!).
            let action = if was && i.on_foot && !i.blocked { AimAction::ClearToWalk } else { AimAction::None };
            return AimPlan { action, active: false, live_speed_mps: None, standing: false, status_restart: false };
        }

        let speed = i.vel[0].hypot(i.vel[1]);
        let move_class: u8 = if speed < AIM_STAND_SPEED_MPS {
            0
        } else if speed < AIM_RUN_SPEED_MPS {
            1
        } else {
            2
        };
        let standing = move_class == 0;

        let aim_dir = {
            let dx = i.aim_at[0] - i.here[0];
            let dy = i.aim_at[1] - i.here[1];
            let dz = i.aim_at[2] - i.here[2];
            let len = (dx * dx + dy * dy + dz * dz).sqrt();
            if len > 1e-3 { [dx / len, dy / len, dz / len] } else { [0.0, 1.0, 0.0] }
        };
        let move_dir = if !standing && speed > 1e-3 { [i.vel[0] / speed, i.vel[1] / speed] } else { [0.0, 0.0] };

        let age = i.frame.saturating_sub(self.last_issue_frame);
        let status_restart = self.active && i.task_ended && age >= AIM_STATUS_MIN_AGE_FRAMES;
        let aim_dot = self.last_aim_dir[0] * aim_dir[0]
            + self.last_aim_dir[1] * aim_dir[1]
            + self.last_aim_dir[2] * aim_dir[2];
        let move_dot = self.last_move_dir[0] * move_dir[0] + self.last_move_dir[1] * move_dir[1];
        let changed = aim_dot < AIM_DIR_COS_THRESH
            || move_class != self.last_move_class
            || (!standing && self.last_move_class != 0 && move_dot < AIM_MOVE_DIR_COS_THRESH);
        let need_issue = !self.active || status_restart || (age >= AIM_RENEW_MIN_FRAMES && changed);

        if need_issue {
            if standing && status_restart {
                // Standing edge case (NOTES §2.4): alternate a 0.5 m nudge with move_blend=0.0
                // so the ped stays planted instead of immediately finishing arrival.
                self.stand_nudge = !self.stand_nudge;
            } else if !standing {
                self.stand_nudge = false;
            }
            let (go_coord, move_blend) = if standing {
                let go = if self.stand_nudge {
                    let xy = aim_dir[0].hypot(aim_dir[1]);
                    let (ax, ay) = if xy > 1e-3 { (aim_dir[0] / xy, aim_dir[1] / xy) } else { (0.0, 1.0) };
                    [i.here[0] + ax * 0.5, i.here[1] + ay * 0.5, i.here[2]]
                } else {
                    i.here
                };
                (go, 0.0)
            } else {
                let lead = (1.5 * speed).max(3.0);
                let go = [
                    i.target_pos[0] + move_dir[0] * lead,
                    i.target_pos[1] + move_dir[1] * lead,
                    i.target_pos[2],
                ];
                (go, if move_class == 1 { 1.0 } else { 2.0 })
            };
            self.active = true;
            self.last_issue_frame = i.frame;
            self.last_aim_dir = aim_dir;
            self.last_move_dir = move_dir;
            self.last_move_class = move_class;
            AimPlan {
                action: AimAction::Issue {
                    go_coord,
                    aim_coord: i.aim_at,
                    move_blend,
                    target_speed_mps: if standing { 0.0 } else { speed },
                },
                active: true,
                live_speed_mps: Some(if standing { 0.0 } else { speed }),
                standing,
                status_restart,
            }
        } else {
            AimPlan {
                action: AimAction::Hold,
                active: true,
                live_speed_mps: Some(if standing { 0.0 } else { speed }),
                standing,
                status_restart: false,
            }
        }
    }
}

// ---- Phase 4: Native jump / vault / climb sender & receiver state machines -------------------

/// Verified `GET_SCRIPT_TASK_STATUS` command IDs for `TASK_JUMP` (`0x044E3330`) and `TASK_CLIMB` (`0x044EB1D0`).
pub const CMD_ID_JUMP: u32 = 0x70;
pub const CMD_ID_CLIMB: u32 = 0x13;
/// Engagement monitor window (frames, ~200 ms at 60 FPS) before falling back to smooth XYZ tracking.
pub const AIR_ENGAGE_FRAMES: u64 = 12;
/// Maximum distance (m) from takeoff/target to invoke native `TASK_JUMP` / `TASK_CLIMB`.
pub const AIR_TRIGGER_MAX_DIST_M: f32 = 2.5;
/// Safety timeout (ms) for jump / climb so a copy can never stay stuck in air mode.
pub const AIR_TIMEOUT_MS: f64 = 1800.0;
/// Safety timeout (ms) for passive falls (stepping off high ledges/roofs).
pub const AIR_FALL_TIMEOUT_MS: f64 = 4000.0;
/// Horizontal error (m) above which airborne copies apply gentle XY-only convergence (never touch Z).
pub const AIR_XY_CONVERGE_MIN_M: f32 = 0.8;

/// Native on-foot movement/air predicates read on the sender each tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct JumpReading {
    pub on_foot: bool,
    pub menu_open: bool,
    pub pos: [f32; 3],
    pub heading_deg: f32,
    pub vel: [f32; 3],
    pub is_jumping: Option<bool>,
    pub is_climbing: Option<bool>,
    pub is_vaulting: Option<bool>,
    pub is_falling: Option<bool>,
    pub in_air: Option<bool>,
    pub is_sprinting: Option<bool>,
    /// Fallback keyboard/pad jump button state used ONLY when `is_jumping` is `None`.
    pub jump_key_held: bool,
    pub now_ms: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JumpSenderEvent {
    pub jumped: bool,
    pub vaulted: bool,
    pub climbed: bool,
}

/// Sender-side jump/vault/climb detector populating `act::*` bits, `ActionState::jumps`, and `ActionExtra`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct JumpSender {
    was_jumping: bool,
    was_climbing: bool,
    jump_was_down: bool,
    jump_pressed_ms: Option<f64>,
    fallback_in_air_until_ms: Option<f64>,
    extra: ActionExtra,
}

impl JumpSender {
    pub fn extra(&self) -> Option<ActionExtra> {
        self.extra.has(aextra::CLIMB).then_some(self.extra)
    }

    pub fn step(&mut self, r: &JumpReading, a: &mut ActionState) -> JumpSenderEvent {
        let mut ev = JumpSenderEvent::default();
        if !r.on_foot {
            self.was_jumping = false;
            self.was_climbing = false;
            self.jump_was_down = r.jump_key_held;
            self.jump_pressed_ms = None;
            return ev;
        }

        let climbing = r.is_climbing.unwrap_or(false);
        let vaulting = r.is_vaulting.unwrap_or(false);
        let falling = r.is_falling.unwrap_or(false);
        let sprinting = r.is_sprinting.unwrap_or(false);
        let cur_climb = climbing || vaulting;

        if climbing {
            a.flags |= act::CLIMBING;
        }
        if vaulting {
            a.flags |= act::VAULTING;
        }
        if falling {
            a.flags |= act::FALLING;
        }
        if sprinting {
            a.flags |= act::SPRINTING;
        }
        if r.in_air == Some(true) {
            a.flags |= act::IN_AIR;
        }

        // Climb / vault rising edge: increment counter and snapshot exact ledge takeoff pos + heading.
        if cur_climb && !self.was_climbing {
            self.extra.have |= aextra::CLIMB;
            self.extra.climbs = self.extra.climbs.wrapping_add(1);
            self.extra.climb_kind = if vaulting { climb_kind::VAULT } else { climb_kind::CLIMB };
            self.extra.climb_pos = r.pos;
            self.extra.climb_heading_deg = r.heading_deg;
            if vaulting {
                ev.vaulted = true;
            } else {
                ev.climbed = true;
            }
        }
        self.was_climbing = cur_climb;

        // Jump rising edge: native PED::IS_PED_JUMPING when available, else key+vz fallback.
        if let Some(jumping) = r.is_jumping {
            if jumping {
                a.flags |= act::JUMPING;
                if !self.was_jumping && !cur_climb {
                    a.jumps = a.jumps.wrapping_add(1);
                    ev.jumped = true;
                }
            }
            self.was_jumping = jumping;
            self.jump_was_down = r.jump_key_held;
            self.jump_pressed_ms = None;
        } else {
            if r.jump_key_held && !self.jump_was_down && !r.menu_open {
                self.jump_pressed_ms = Some(r.now_ms);
            }
            self.jump_was_down = r.jump_key_held;
            if let Some(t) = self.jump_pressed_ms {
                if r.now_ms - t > 600.0 {
                    self.jump_pressed_ms = None;
                } else if r.vel[2] > 1.2 {
                    a.jumps = a.jumps.wrapping_add(1);
                    ev.jumped = true;
                    self.jump_pressed_ms = None;
                    self.fallback_in_air_until_ms = Some(r.now_ms + 900.0);
                }
            }
            if r.in_air.is_none() && self.fallback_in_air_until_ms.is_some_and(|t| r.now_ms < t) {
                a.flags |= act::IN_AIR;
            }
        }
        ev
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AirInput {
    pub frame: u64,
    pub now_ms: f64,
    pub enabled: bool,
    pub on_foot: bool,
    pub blocked: bool,
    pub jump_edge: bool,
    /// `Some((climb_kind, climb_pos, climb_heading_deg))` on `ActionExtra::climbs` rising edge.
    pub climb_edge: Option<(u8, [f32; 3], f32)>,
    pub remote_flags: u32,
    pub here: [f32; 3],
    pub target_pos: [f32; 3],
    pub copy_jumping: bool,
    pub copy_climbing_or_vaulting: bool,
    pub copy_falling: bool,
    pub copy_in_air: bool,
    pub has_task_jump: bool,
    pub has_task_climb: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AirAction {
    /// Grounded: normal locomotion / aiming runs.
    None,
    /// Invoke `TASK_JUMP(&h)` (`0x044E3330`).
    TriggerJump,
    /// Align via `_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` (`keep_tasks = 1`) then invoke `TASK_CLIMB(&h)` (`0x044EB1D0`).
    TriggerClimb { align_pos: [f32; 3], align_heading_deg: f32, kind: u8 },
    /// Jump/climb/fall engaged: skip go-straight, optional XY-only gentle convergence if `err_xy > 0.8 m`.
    TrackXyOnly,
    /// Task did not engage within 12 frames (or RVA missing/too far): smooth XYZ tracking until remote lands.
    FallbackXyz,
    /// Returned to ground: call `loco.forget()` and resume walking immediately.
    Landed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AirPlan {
    pub action: AirAction,
    /// True on the frame transitioning to 12-frame fallback (for rate-limited `"Co-op: jump:"` log).
    pub entered_fallback: bool,
    pub kind_label: &'static str,
}

impl AirPlan {
    pub fn active(&self) -> bool {
        !matches!(self.action, AirAction::None | AirAction::Landed)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum AirMode {
    #[default]
    Grounded,
    Jump { started_frame: u64, started_ms: f64, engaged: bool, fallback: bool },
    Climb { started_frame: u64, started_ms: f64, kind: u8, engaged: bool, fallback: bool },
    Fall { started_frame: u64, started_ms: f64, engaged: bool, fallback: bool },
}

/// Per-copy receiver state machine driving `TASK_JUMP` / `TASK_CLIMB`, engagement monitoring,
/// 12-frame fallback, and instant landing handoff (zero 900 ms freeze).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AirTracker {
    mode: AirMode,
}

impl AirTracker {
    pub fn reset(&mut self) {
        self.mode = AirMode::Grounded;
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.mode, AirMode::Grounded)
    }

    fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    }

    pub fn step(&mut self, i: &AirInput) -> AirPlan {
        let none = AirPlan { action: AirAction::None, entered_fallback: false, kind_label: "none" };
        if !i.enabled || !i.on_foot || i.blocked {
            self.mode = AirMode::Grounded;
            return none;
        }

        // 1. Climb / vault trigger takes priority over plain jump.
        if let Some((kind, align_pos, align_heading_deg)) = i.climb_edge {
            let label = if kind == climb_kind::VAULT { "vault" } else { "climb" };
            let dist = Self::dist3(i.here, align_pos);
            if i.has_task_climb && dist <= AIR_TRIGGER_MAX_DIST_M && align_pos.iter().all(|v| v.is_finite()) && align_heading_deg.is_finite() {
                self.mode = AirMode::Climb { started_frame: i.frame, started_ms: i.now_ms, kind, engaged: false, fallback: false };
                return AirPlan {
                    action: AirAction::TriggerClimb { align_pos, align_heading_deg, kind },
                    entered_fallback: false,
                    kind_label: label,
                };
            }
            self.mode = AirMode::Climb { started_frame: i.frame, started_ms: i.now_ms, kind, engaged: false, fallback: true };
            return AirPlan { action: AirAction::FallbackXyz, entered_fallback: true, kind_label: label };
        }

        // 2. Jump trigger (when not currently climbing/vaulting).
        if i.jump_edge && !matches!(self.mode, AirMode::Climb { .. }) {
            let dist = Self::dist3(i.here, i.target_pos);
            if i.has_task_jump && dist <= AIR_TRIGGER_MAX_DIST_M && !i.copy_jumping && !i.copy_in_air {
                self.mode = AirMode::Jump { started_frame: i.frame, started_ms: i.now_ms, engaged: false, fallback: false };
                return AirPlan { action: AirAction::TriggerJump, entered_fallback: false, kind_label: "jump" };
            }
            if !i.has_task_jump || dist > AIR_TRIGGER_MAX_DIST_M {
                self.mode = AirMode::Jump { started_frame: i.frame, started_ms: i.now_ms, engaged: false, fallback: true };
                return AirPlan { action: AirAction::FallbackXyz, entered_fallback: !i.has_task_jump, kind_label: "jump" };
            }
        }

        // 3. Passive fall (stepped off a ledge/roof without jumping or climbing).
        if matches!(self.mode, AirMode::Grounded)
            && (i.remote_flags & act::FALLING) != 0
            && (i.remote_flags & (act::JUMPING | act::CLIMBING | act::VAULTING)) == 0
        {
            self.mode = AirMode::Fall {
                started_frame: i.frame,
                started_ms: i.now_ms,
                engaged: i.copy_falling || i.copy_in_air,
                fallback: false,
            };
        }

        // 4. Monitor active air mode: engagement, 12-frame fallback, landing handoff, safety timeout.
        match self.mode {
            AirMode::Grounded => none,
            AirMode::Jump { started_frame, started_ms, mut engaged, mut fallback } => {
                let copy_air = i.copy_jumping || i.copy_in_air;
                let remote_air = (i.remote_flags & (act::JUMPING | act::IN_AIR | act::FALLING)) != 0;
                if copy_air {
                    engaged = true;
                }
                let elapsed_f = i.frame.saturating_sub(started_frame);
                let elapsed_ms = i.now_ms - started_ms;
                if elapsed_ms >= AIR_TIMEOUT_MS
                    || (engaged && !copy_air && !remote_air)
                    || (fallback && !remote_air)
                    || (!engaged && !fallback && elapsed_f >= AIR_ENGAGE_FRAMES && !remote_air)
                {
                    self.mode = AirMode::Grounded;
                    return AirPlan { action: AirAction::Landed, entered_fallback: false, kind_label: "jump" };
                }
                let mut entered_fallback = false;
                if !engaged && !fallback && elapsed_f >= AIR_ENGAGE_FRAMES && remote_air {
                    fallback = true;
                    entered_fallback = true;
                }
                self.mode = AirMode::Jump { started_frame, started_ms, engaged, fallback };
                AirPlan {
                    action: if fallback { AirAction::FallbackXyz } else { AirAction::TrackXyOnly },
                    entered_fallback,
                    kind_label: "jump",
                }
            }
            AirMode::Climb { started_frame, started_ms, kind, mut engaged, mut fallback } => {
                let label = if kind == climb_kind::VAULT { "vault" } else { "climb" };
                let copy_climb = i.copy_climbing_or_vaulting || i.copy_in_air;
                let remote_climb = (i.remote_flags & (act::CLIMBING | act::VAULTING | act::IN_AIR)) != 0;
                if copy_climb {
                    engaged = true;
                }
                let elapsed_f = i.frame.saturating_sub(started_frame);
                let elapsed_ms = i.now_ms - started_ms;
                if elapsed_ms >= AIR_TIMEOUT_MS
                    || (engaged && !copy_climb && !remote_climb)
                    || (fallback && !remote_climb)
                    || (!engaged && !fallback && elapsed_f >= AIR_ENGAGE_FRAMES && !remote_climb)
                {
                    self.mode = AirMode::Grounded;
                    return AirPlan { action: AirAction::Landed, entered_fallback: false, kind_label: label };
                }
                let mut entered_fallback = false;
                if !engaged && !fallback && elapsed_f >= AIR_ENGAGE_FRAMES && remote_climb {
                    fallback = true;
                    entered_fallback = true;
                }
                self.mode = AirMode::Climb { started_frame, started_ms, kind, engaged, fallback };
                AirPlan {
                    action: if fallback { AirAction::FallbackXyz } else { AirAction::TrackXyOnly },
                    entered_fallback,
                    kind_label: label,
                }
            }
            AirMode::Fall { started_frame, started_ms, mut engaged, mut fallback } => {
                let copy_fall = i.copy_falling || i.copy_in_air;
                let remote_fall = (i.remote_flags & (act::FALLING | act::IN_AIR)) != 0;
                if copy_fall {
                    engaged = true;
                }
                let elapsed_f = i.frame.saturating_sub(started_frame);
                let elapsed_ms = i.now_ms - started_ms;
                if elapsed_ms >= AIR_FALL_TIMEOUT_MS || (!remote_fall && !copy_fall) {
                    self.mode = AirMode::Grounded;
                    return AirPlan { action: AirAction::Landed, entered_fallback: false, kind_label: "fall" };
                }
                let mut entered_fallback = false;
                if !engaged && !fallback && elapsed_f >= AIR_ENGAGE_FRAMES && remote_fall {
                    fallback = true;
                    entered_fallback = true;
                }
                self.mode = AirMode::Fall { started_frame, started_ms, engaged, fallback };
                AirPlan {
                    action: if fallback { AirAction::FallbackXyz } else { AirAction::TrackXyOnly },
                    entered_fallback,
                    kind_label: "fall",
                }
            }
        }
    }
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
        st.engine = gottwoapples_coop_proto::health_to_u8(0.4);
        let p = plan_car(&mut ap, 0, Some(&st), true, 1100.0);
        assert!(p.damage.is_some_and(|d| (d[0] - 0.4).abs() < 0.01));
        st.engine = gottwoapples_coop_proto::health_to_u8(0.1);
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

#[cfg(test)]
mod radio_tests {
    use super::*;
    use gottwoapples_coop_proto::{RADIO_ENABLED, RADIO_HAS_TRACK};

    fn rad_on(station: u32, list: u32, sound: u32, time_ms: u32, sent_ms: u32) -> VehRadio {
        VehRadio {
            flags: RADIO_ENABLED | RADIO_HAS_TRACK,
            station_hash: station,
            track_list_hash: list,
            track_sound_hash: sound,
            track_time_ms: time_ms,
            sent_server_ms: sent_ms,
        }
    }

    fn rad_off() -> VehRadio {
        VehRadio { flags: 0, station_hash: HASH_RADIO_OFF, ..VehRadio::default() }
    }

    #[test]
    fn radio_emitter_applies_on_edge_reverify_and_passenger_exit() {
        let mut ap = RadioApply::default();
        let st_a = rad_on(0x1001, 0x10, 0x20, 5000, 100);
        // Matching local state produces no write.
        assert_eq!(ap.plan_emitter(&st_a, true, 0x1001, false, 100.0), RadioEmitterAction::None);
        // Changing station produces exactly one write; while still retuning (local hasn't updated yet),
        // we don't spam every frame before RADIO_REVERIFY_MS.
        let st_b = rad_on(0x1002, 0x10, 0x21, 5000, 200);
        assert_eq!(ap.plan_emitter(&st_b, true, 0x1001, false, 200.0), RadioEmitterAction::TuneOn(0x1002));
        assert_eq!(ap.plan_emitter(&st_b, true, 0x1001, false, 500.0), RadioEmitterAction::None);
        // Once local catches up, still no write.
        assert_eq!(ap.plan_emitter(&st_b, true, 0x1002, false, 2500.0), RadioEmitterAction::None);
        // Ambient reset after re-verify interval -> re-applies.
        assert_eq!(ap.plan_emitter(&st_b, false, 0, false, 2500.0), RadioEmitterAction::TuneOn(0x1002));
        // Turning OFF triggers one TurnOff write.
        assert_eq!(ap.plan_emitter(&rad_off(), true, 0x1002, false, 2600.0), RadioEmitterAction::TurnOff);
        assert_eq!(ap.plan_emitter(&rad_off(), false, 0, false, 2700.0), RadioEmitterAction::None);
        // Riding as passenger then exiting: if the game turns the copy emitter off on exit,
        // it is restored immediately within the post-exit window (no 2s wait).
        assert_eq!(ap.plan_emitter(&st_b, false, 0, true, 3000.0), RadioEmitterAction::TuneOn(0x1002));
        assert_eq!(ap.plan_emitter(&st_b, true, 0x1002, true, 3200.0), RadioEmitterAction::None);
        // Frame of exit: still on.
        assert_eq!(ap.plan_emitter(&st_b, true, 0x1002, false, 3400.0), RadioEmitterAction::None);
        // Next frame: game turned emitter off on exit -> immediately re-applied!
        assert_eq!(ap.plan_emitter(&st_b, false, 0, false, 3416.0), RadioEmitterAction::TuneOn(0x1002));
    }

    #[test]
    fn radio_station_authority_respects_local_driver_passenger_and_range() {
        let r = rad_on(0xAAAA, 0x1, 0x2, 10_000, 1000);
        let c_far = RadioStationCandidate { vehicle_id: 1, entity: 10, station_hash: 0xAAAA, radio: r, dist_m: 40.0, local_passenger: false };
        let c_near = RadioStationCandidate { vehicle_id: 2, entity: 20, station_hash: 0xAAAA, radio: r, dist_m: 12.0, local_passenger: false };
        let c_pass = RadioStationCandidate { vehicle_id: 3, entity: 30, station_hash: 0xAAAA, radio: r, dist_m: 25.0, local_passenger: true };

        // Far car > 35 m ignored.
        assert!(pick_station_authority(&[c_far], None).is_empty());
        // Local driver on same station blocks all remote peers from hijacking it.
        assert!(pick_station_authority(&[c_near, c_pass], Some(0xAAAA)).is_empty());
        // Passenger car beats closer non-seated friend car.
        let win = pick_station_authority(&[c_near, c_pass, c_far], Some(0xBBBB));
        assert_eq!(win.len(), 1);
        assert_eq!(win[0].vehicle_id, 3);
        // Without passenger, nearest car within 35 m wins.
        let c_mid = RadioStationCandidate { vehicle_id: 4, entity: 40, station_hash: 0xAAAA, radio: r, dist_m: 20.0, local_passenger: false };
        let win2 = pick_station_authority(&[c_mid, c_near, c_far], None);
        assert_eq!(win2.len(), 1);
        assert_eq!(win2[0].vehicle_id, 2);
    }

    #[test]
    fn radio_track_sync_hysteresis_cooldowns_and_near_end_guard() {
        let mut st = RadioTrackState::default();
        // Latency compensation: sent at 1000 ms with track_time 20.0 s, clock now 1500 ms -> target 20.5 s.
        let r = rad_on(0xAAAA, 0x11, 0x22, 20_000, 1000);
        assert!((compute_target_s(&r, 1500) - 20.5).abs() < 1e-6);

        // Retuning defers all track ops.
        assert_eq!(plan_track_sync(&mut st, &r, 1500, None, true, 1500.0), RadioTrackAction::None);

        // Wrong song (or DJ talk = None) triggers ForceTrack once, then suppresses for 3000 ms.
        assert_eq!(
            plan_track_sync(&mut st, &r, 1500, Some((0x99, 10.0, 180.0)), false, 1500.0),
            RadioTrackAction::ForceTrack { list_hash: 0x11, sound_hash: 0x22, target_s: 20.5 }
        );
        assert_eq!(
            plan_track_sync(&mut st, &r, 2000, Some((0x99, 10.5, 180.0)), false, 2000.0),
            RadioTrackAction::None,
            "3s force debounce"
        );

        // Same song within 2.0 s tolerance -> no seek (even after cooldown).
        assert_eq!(
            plan_track_sync(&mut st, &r, 1500, Some((0x22, 19.0, 180.0)), false, 6000.0),
            RadioTrackAction::None
        );

        // Same song drifted by > 2.0 s -> seeks once, then suppresses for 4000 ms.
        match plan_track_sync(&mut st, &r, 1500, Some((0x22, 15.0, 180.0)), false, 6000.0) {
            RadioTrackAction::Seek { target_s, drift_s } => {
                assert!((target_s - 20.5).abs() < 1e-6);
                assert!((drift_s - 5.5).abs() < 1e-6);
            }
            other => panic!("expected Seek, got {other:?}"),
        }
        assert_eq!(
            plan_track_sync(&mut st, &r, 1500, Some((0x22, 15.0, 180.0)), false, 9500.0),
            RadioTrackAction::None,
            "4s seek cooldown"
        );
        // After 4000 ms cooldown, seeks again if still drifted.
        assert!(matches!(
            plan_track_sync(&mut st, &r, 1500, Some((0x22, 15.0, 180.0)), false, 10_000.0),
            RadioTrackAction::Seek { .. }
        ));

        // Near-end guard: within 2.0 s of track duration -> no seek.
        let r_end = rad_on(0xAAAA, 0x11, 0x22, 178_500, 15_000);
        assert_eq!(
            plan_track_sync(&mut st, &r_end, 15_000, Some((0x22, 170.0, 180.0)), false, 20_000.0),
            RadioTrackAction::None
        );
    }

    #[test]
    fn weapon_unarmed_hash_normalizes_to_zero() {
        assert_eq!(normalize_weapon_hash(0, UNARMED_HUMAN_HASH), 0);
        assert_eq!(normalize_weapon_hash(UNARMED_HUMAN_HASH, UNARMED_HUMAN_HASH), 0);
        assert_eq!(normalize_weapon_hash(UNARMED_HUMAN_HASH, 0), 0);
        assert_eq!(normalize_weapon_hash(0x1B06_D571, UNARMED_HUMAN_HASH), 0x1B06_D571);
    }

    #[test]
    fn shot_counter_handles_ammo_delta_full_auto_stagger_infinite_ammo_and_swaps() {
        let mut sc = ShotCounter::default();
        let pistol = 0x1B06_D571;
        let rifle = 0xBFE2_56D4;

        // Unarmed never counts shots.
        assert_eq!(sc.step(0, None, true, true).total, 0);

        // Equipping a weapon establishes baseline ammo without phantom shots.
        assert_eq!(sc.step(pistol, Some(100), false, false).total, 0);

        // Same-frame ammo drop + shot_timer + is_shooting counts ONCE (from ammo).
        let c1 = sc.step(pistol, Some(99), true, true);
        assert_eq!((c1.total, c1.from_ammo, c1.from_fallback), (1, 1, 0));
        // Next frame: shooting flag still held, no ammo drop -> 0.
        assert_eq!(sc.step(pistol, Some(99), false, true).total, 0);

        // Full-auto burst while is_shooting stays continuously true: every ammo drop counts 1:1 (capped at 4).
        let c2 = sc.step(pistol, Some(98), false, true);
        assert_eq!((c2.total, c2.from_ammo), (1, 1));
        let c3 = sc.step(pistol, Some(96), false, true);
        assert_eq!((c3.total, c3.from_ammo), (2, 2));
        let c_cap = sc.step(pistol, Some(80), false, true);
        assert_eq!((c_cap.total, c_cap.from_ammo), (4, 4));

        // Reload / ammo gain never counts shots.
        assert_eq!(sc.step(pistol, Some(120), false, false).total, 0);

        // 1-frame stagger: shot_timer fires on frame N, ammo drops on frame N+1 -> counts ONCE total!
        sc.step(pistol, Some(120), false, false);
        sc.step(pistol, Some(120), false, false);
        let st_n = sc.step(pistol, Some(120), true, true);
        assert_eq!((st_n.total, st_n.from_fallback), (1, 1));
        let st_n1 = sc.step(pistol, Some(119), false, true);
        assert_eq!(st_n1.total, 0, "staggered ammo decrement reconciled with fallback credit");

        // Weapon swap from 119 pistol ammo to 12 rifle ammo must NOT emit phantom shots!
        assert_eq!(sc.step(rifle, Some(12), false, false).total, 0);

        // Infinite ammo (ammo stays 12): shot_timer counts each shot cleanly.
        let inf1 = sc.step(rifle, Some(12), true, true);
        assert_eq!((inf1.total, inf1.from_fallback), (1, 1));
        assert_eq!(sc.step(rifle, Some(12), false, true).total, 0);
        let inf2 = sc.step(rifle, Some(12), true, true);
        assert_eq!((inf2.total, inf2.from_fallback), (1, 1));

        // Missing ammo RVAs (ammo = None): falls back to shot_timer + IS_PED_SHOOTING rising edge.
        let mut sc2 = ShotCounter::default();
        assert_eq!(sc2.step(rifle, None, false, false).total, 0);
        assert_eq!(sc2.step(rifle, None, false, true).total, 1);
        assert_eq!(sc2.step(rifle, None, false, true).total, 0);
        assert_eq!(sc2.step(rifle, None, true, true).total, 1);
    }

    #[test]
    fn peer_shot_batch_and_muzzle_segment_enforce_safety_caps() {
        // Normal bursts + wraparound across u16::MAX.
        assert_eq!(plan_peer_shots(10, 10, 0.05, true), ShotBatch { spawn: 0, dropped: 0 });
        assert_eq!(plan_peer_shots(10, 12, 0.05, true), ShotBatch { spawn: 2, dropped: 0 });
        assert_eq!(plan_peer_shots(u16::MAX, 2, 0.05, true), ShotBatch { spawn: 3, dropped: 0 });
        // Capped at 4 per frame for delta 5..=8.
        assert_eq!(plan_peer_shots(0, 6, 0.05, true), ShotBatch { spawn: 4, dropped: 2 });
        // Delta > 8 dropped completely (reconnect/stall).
        assert_eq!(plan_peer_shots(0, 20, 0.05, true), ShotBatch { spawn: 0, dropped: 20 });
        // Stale state (> 1 s) or unarmed dropped.
        assert_eq!(plan_peer_shots(0, 2, 1.5, true), ShotBatch { spawn: 0, dropped: 2 });
        assert_eq!(plan_peer_shots(0, 2, 0.05, false), ShotBatch { spawn: 0, dropped: 2 });

        // Valid weapon entity muzzle offsets +0.35 m along aim direction.
        let (s, e, used_wep) =
            compute_bullet_segment(Some([0.0, 0.5, 1.2]), [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0], [0.0, 20.5, 1.2])
                .unwrap();
        assert!(used_wep);
        assert!((s[1] - 0.85).abs() < 1e-4);
        assert_eq!(e, [0.0, 20.5, 1.2]);

        // Bogus distant weapon entity (> 3 m) falls back to ped-relative muzzle.
        let (s2, _, used_wep2) =
            compute_bullet_segment(Some([50.0, 50.0, 1.2]), [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0], [0.0, 10.0, 0.45])
                .unwrap();
        assert!(!used_wep2);
        assert!((s2[1] - 0.80).abs() < 1e-4);
        assert!((s2[2] - 0.45).abs() < 1e-4);

        // Very close aim_at (< 1.0 m from muzzle) extends to 20 m along aim ray.
        let (s3, e3, _) =
            compute_bullet_segment(Some([0.0, 0.0, 1.0]), [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0], [0.0, 0.5, 1.0])
                .unwrap();
        let len = ((e3[0] - s3[0]).powi(2) + (e3[1] - s3[1]).powi(2) + (e3[2] - s3[2]).powi(2)).sqrt();
        assert!((len - EXTENDED_BULLET_LEN_M).abs() < 1e-3);
    }

    #[test]
    fn aim_state_machine_handles_standing_moving_status_restart_grace_and_clean_exit() {
        let mut sm = AimStateMachine::default();
        let base_in = AimInput {
            frame: 10,
            now_ms: 1000.0,
            enabled: true,
            on_foot: true,
            armed: true,
            blocked: false,
            remote_aiming: true,
            just_fired: false,
            here: [0.0, 0.0, 0.0],
            target_pos: [0.0, 0.0, 0.0],
            vel: [0.0, 0.0, 0.0],
            aim_at: [0.0, 30.0, 1.0],
            task_ended: false,
        };
        // Entry: standing aim issues move_blend = 0.0 at here.
        let p0 = sm.step(&base_in);
        assert!(p0.active && p0.standing);
        assert!(matches!(p0.action, AimAction::Issue { go_coord, move_blend, .. } if go_coord == [0.0, 0.0, 0.0] && move_blend == 0.0));
        // Small aim jitter within 6 frames -> Hold (no task twitch).
        let p1 = sm.step(&AimInput { frame: 12, now_ms: 1033.0, aim_at: [1.0, 30.0, 1.0], ..base_in });
        assert_eq!(p1.action, AimAction::Hold);
        // Task finished on arrival while standing -> status_restart alternates 0.5 m nudge with blend 0.0!
        assert!(sm.needs_status_check(13));
        let p2 = sm.step(&AimInput { frame: 13, now_ms: 1050.0, task_ended: true, ..base_in });
        assert!(p2.status_restart);
        assert!(matches!(p2.action, AimAction::Issue { go_coord, move_blend, .. } if (go_coord[1] - 0.5).abs() < 1e-2 && move_blend == 0.0));
        // Transition to strafing/moving aim after >= 6 frames -> Issue moving go_coord with blend 1.0.
        let p3 = sm.step(&AimInput { frame: 20, now_ms: 1166.0, vel: [1.8, 0.0, 0.0], ..base_in });
        assert!(!p3.standing);
        assert!(matches!(p3.action, AimAction::Issue { go_coord, move_blend, .. } if go_coord[0] >= 3.0 && move_blend == 1.0));
        // Release remote_aiming: stays active for 12 grace frames, then emits ClearToWalk once!
        let mut last_act = AimAction::Hold;
        for k in 1..=AIM_RELEASE_GRACE_FRAMES {
            let pk = sm.step(&AimInput { frame: 20 + u64::from(k), now_ms: 1166.0 + f64::from(k) * 16.0, remote_aiming: false, vel: [0.0; 3], ..base_in });
            assert!(pk.active, "still in grace on frame {k}");
            last_act = pk.action;
        }
        let _ = last_act;
        let p_exit = sm.step(&AimInput {
            frame: 20 + u64::from(AIM_RELEASE_GRACE_FRAMES) + 1,
            now_ms: 1500.0,
            remote_aiming: false,
            vel: [0.0; 3],
            ..base_in
        });
        assert!(!p_exit.active);
        assert_eq!(p_exit.action, AimAction::ClearToWalk);
        // Subsequent idle frame emits None (does not re-clear).
        let p_idle = sm.step(&AimInput { frame: 40, now_ms: 1600.0, remote_aiming: false, ..base_in });
        assert_eq!(p_idle.action, AimAction::None);

        // Hip-fire raises gun for 350 ms even without remote_aiming.
        let p_hip = sm.step(&AimInput { frame: 50, now_ms: 2000.0, remote_aiming: false, just_fired: true, ..base_in });
        assert!(p_hip.active && matches!(p_hip.action, AimAction::Issue { .. }));
        // If blocked (e.g. peer jumps/ragdolls), exit does NOT emit ClearToWalk (preserves jump/ragdoll task!).
        let p_blk = sm.step(&AimInput { frame: 51, now_ms: 2016.0, remote_aiming: false, blocked: true, ..base_in });
        assert!(!p_blk.active);
        assert_eq!(p_blk.action, AimAction::None);
    }

    #[test]
    fn jump_sender_and_air_tracker_handle_jump_vault_climb_engagement_and_fallback() {
        // Sender: native predicates set flags, jump edge increments jumps, vault/climb sets ActionExtra.
        let mut js = JumpSender::default();
        let mut a = ActionState::default();
        let base_r = JumpReading {
            on_foot: true,
            menu_open: false,
            pos: [10.0, 20.0, 5.0],
            heading_deg: 90.0,
            vel: [0.0, 3.0, 0.0],
            is_jumping: Some(false),
            is_climbing: Some(false),
            is_vaulting: Some(false),
            is_falling: Some(false),
            in_air: Some(false),
            is_sprinting: Some(true),
            jump_key_held: false,
            now_ms: 100.0,
        };
        let ev0 = js.step(&base_r, &mut a);
        assert!(!ev0.jumped && a.flags & act::SPRINTING != 0 && js.extra().is_none());

        a.flags = 0;
        let ev1 = js.step(&JumpReading { is_jumping: Some(true), in_air: Some(true), ..base_r }, &mut a);
        assert!(ev1.jumped && a.jumps == 1 && a.flags & (act::JUMPING | act::IN_AIR) == (act::JUMPING | act::IN_AIR));
        // Held jumping does not double-increment.
        a.flags = 0;
        let ev2 = js.step(&JumpReading { is_jumping: Some(true), in_air: Some(true), ..base_r }, &mut a);
        assert!(!ev2.jumped && a.jumps == 1);

        // Vault rising edge snapshots climb_pos + climb_heading_deg in ActionExtra.
        a.flags = 0;
        let ev3 = js.step(&JumpReading { is_vaulting: Some(true), pos: [11.0, 21.0, 5.5], heading_deg: 45.0, ..base_r }, &mut a);
        assert!(ev3.vaulted && a.flags & act::VAULTING != 0);
        let ex = js.extra().expect("ActionExtra populated");
        assert_eq!((ex.climbs, ex.climb_kind, ex.climb_pos, ex.climb_heading_deg), (1, climb_kind::VAULT, [11.0, 21.0, 5.5], 45.0));

        // Receiver: normal jump engages, tracks XY-only, lands cleanly on touchdown.
        let mut at = AirTracker::default();
        let base_air = AirInput {
            frame: 100,
            now_ms: 1000.0,
            enabled: true,
            on_foot: true,
            blocked: false,
            jump_edge: false,
            climb_edge: None,
            remote_flags: 0,
            here: [10.0, 20.0, 5.0],
            target_pos: [10.2, 20.1, 5.0],
            copy_jumping: false,
            copy_climbing_or_vaulting: false,
            copy_falling: false,
            copy_in_air: false,
            has_task_jump: true,
            has_task_climb: true,
        };
        let p_trig = at.step(&AirInput { jump_edge: true, remote_flags: act::JUMPING | act::IN_AIR, ..base_air });
        assert_eq!(p_trig.action, AirAction::TriggerJump);
        // Engaged on frame 102 -> TrackXyOnly.
        let p_mid = at.step(&AirInput { frame: 102, now_ms: 1033.0, copy_jumping: true, copy_in_air: true, remote_flags: act::IN_AIR, ..base_air });
        assert_eq!(p_mid.action, AirAction::TrackXyOnly);
        // Both landed on frame 120 -> immediate Landed (no 900 ms freeze!).
        let p_land = at.step(&AirInput { frame: 120, now_ms: 1333.0, ..base_air });
        assert_eq!(p_land.action, AirAction::Landed);
        assert!(!at.is_active());

        // Receiver: climb trigger aligns & monitors; if it fails to engage after 12 frames, enters FallbackXyz!
        let p_climb = at.step(&AirInput {
            frame: 200,
            now_ms: 3000.0,
            climb_edge: Some((climb_kind::CLIMB, [10.5, 20.0, 5.0], 90.0)),
            remote_flags: act::CLIMBING,
            ..base_air
        });
        assert!(matches!(p_climb.action, AirAction::TriggerClimb { align_pos, align_heading_deg: 90.0, kind: climb_kind::CLIMB } if align_pos == [10.5, 20.0, 5.0]));
        // Frame 211 (11 frames): still waiting for engagement.
        let p_wait = at.step(&AirInput { frame: 211, now_ms: 3183.0, remote_flags: act::CLIMBING, ..base_air });
        assert_eq!(p_wait.action, AirAction::TrackXyOnly);
        assert!(!p_wait.entered_fallback);
        // Frame 212 (12 frames): copy did not attach -> enters FallbackXyz once!
        let p_fb = at.step(&AirInput { frame: 212, now_ms: 3200.0, remote_flags: act::CLIMBING, ..base_air });
        assert_eq!(p_fb.action, AirAction::FallbackXyz);
        assert!(p_fb.entered_fallback);
        // Remote finishes climbing -> clean Landed!
        let p_done = at.step(&AirInput { frame: 225, now_ms: 3416.0, remote_flags: 0, ..base_air });
        assert_eq!(p_done.action, AirAction::Landed);
    }
}
