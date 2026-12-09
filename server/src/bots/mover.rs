// SPDX-License-Identifier: GPL-3.0-or-later
//! How bots move, and what they look like: plain state and arithmetic, no sockets or game calls.
//! Headings are degrees, 0 = north (+y), turning counter-clockwise, as the game has them.

use gottwoapples_coop_proto::client::{heading_from_quat, quat_from_heading};
use gottwoapples_coop_proto::{PedLooks, PedStatus, VehInputs, VehKit, VehLooks, VehStatus, VehicleState, health_to_u8, looks_version, vflag, vstat};

use super::net::Rng;

/// Walking and running speeds (m/s).
pub const WALK_SPEED: f32 = 1.4;
pub const RUN_SPEED: f32 = 4.5;
/// The character every bot plays (mp_m_freemode_01) and the weapon it holds (unarmed).
pub const PED_MODEL: u64 = 0x705E_61F2;
pub const UNARMED: u32 = 0xA271_9263;

/// The heading of a velocity.
pub fn heading_of(vx: f32, vy: f32) -> f32 {
    (-vx).atan2(vy).to_degrees().rem_euclid(360.0)
}

/// The unit vector a heading points along.
pub fn forward(heading_deg: f32) -> [f32; 2] {
    let h = heading_deg.to_radians();
    [-h.sin(), h.cos()]
}

fn dist2d(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// A random point on the disc of `radius` around `c` (even over the area, not bunched up in the
/// middle).
pub fn point_near(c: [f32; 3], radius: f32, rng: &mut Rng) -> [f32; 3] {
    let a = rng.range(0.0, std::f32::consts::TAU);
    let d = rng.unit().sqrt() * radius;
    [c[0] + a.cos() * d, c[1] + a.sin() * d, c[2]]
}

/// On foot: walk (now and then run) to a random point in the area, wait a moment, repeat.
#[derive(Clone, Debug)]
pub struct Walker {
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading: f32,
    centre: [f32; 3],
    spread: f32,
    target: Option<[f32; 3]>,
    speed: f32,
    wait: f32,
}

impl Walker {
    pub fn new(centre: [f32; 3], spread: f32, rng: &mut Rng) -> Self {
        Self {
            pos: point_near(centre, spread, rng),
            vel: [0.0; 3],
            heading: rng.range(0.0, 360.0),
            centre,
            spread,
            target: None,
            speed: WALK_SPEED,
            wait: rng.range(0.0, 1.0),
        }
    }

    /// Puts the walker somewhere else (got out of a car), standing.
    pub fn place(&mut self, pos: [f32; 3]) {
        self.pos = pos;
        self.vel = [0.0; 3];
        self.target = None;
        self.wait = 0.5;
    }

    /// Moves `dt` seconds on.
    pub fn step(&mut self, dt: f32, rng: &mut Rng) {
        self.vel = [0.0; 3];
        if self.wait > 0.0 {
            self.wait -= dt;
            return;
        }
        let target = *self.target.get_or_insert_with(|| point_near(self.centre, self.spread, rng));
        let d = dist2d(self.pos, target);
        let step = self.speed * dt;
        if d <= step {
            self.pos = [target[0], target[1], self.pos[2]];
            self.target = None;
            self.wait = rng.range(0.5, 2.0);
            self.speed = if rng.chance(0.3) { RUN_SPEED } else { WALK_SPEED };
            return;
        }
        let (dx, dy) = ((target[0] - self.pos[0]) / d, (target[1] - self.pos[1]) / d);
        self.vel = [dx * self.speed, dy * self.speed, 0.0];
        self.pos[0] += self.vel[0] * dt;
        self.pos[1] += self.vel[1] * dt;
        self.heading = heading_of(self.vel[0], self.vel[1]);
    }
}

/// Driving: laps of a circle that passes through where the car is, turning towards the middle of
/// the area so cars stay in it however often they change hands.
#[derive(Clone, Debug)]
pub struct Drive {
    centre: [f32; 2],
    radius: f32,
    speed: f32,
    /// +1 counter-clockwise (turning left), -1 clockwise.
    dir: f32,
    angle: f32,
}

impl Drive {
    /// A lap starting at `car`'s position and heading.
    pub fn through(car: &VehicleState, area: [f32; 3], rng: &mut Rng) -> Self {
        let radius = rng.range(20.0, 45.0);
        let speed = rng.range(10.0, 22.0);
        let f = forward(heading_from_quat(car.rot));
        let left = [-f[1], f[0]];
        let p = [car.pos[0], car.pos[1]];
        let c_left = [p[0] + left[0] * radius, p[1] + left[1] * radius];
        let c_right = [p[0] - left[0] * radius, p[1] - left[1] * radius];
        let d = |c: [f32; 2]| (c[0] - area[0]).powi(2) + (c[1] - area[1]).powi(2);
        let (centre, dir) = if d(c_left) <= d(c_right) { (c_left, 1.0) } else { (c_right, -1.0) };
        let angle = (p[1] - centre[1]).atan2(p[0] - centre[0]);
        Self { centre, radius, speed, dir, angle }
    }

    /// Moves `car` `dt` seconds along the lap.
    pub fn step(&mut self, car: &VehicleState, dt: f32) -> VehicleState {
        self.angle += self.dir * self.speed / self.radius * dt;
        let (s, c) = self.angle.sin_cos();
        let vel = [-s * self.speed * self.dir, c * self.speed * self.dir, 0.0];
        VehicleState {
            pos: [self.centre[0] + c * self.radius, self.centre[1] + s * self.radius, car.pos[2]],
            rot: quat_from_heading(heading_of(vel[0], vel[1])),
            vel,
            steering: (self.dir * 40.0) as i8,
            flags: vflag::ENGINE_ON | vflag::LIGHTS,
            ..*car
        }
    }
}

/// The car a bot spawns: standing, engine off.
pub fn spawn_car(model: u64, pos: [f32; 3], heading: f32) -> VehicleState {
    VehicleState { model, pos, rot: quat_from_heading(heading), ..VehicleState::default() }
}

/// The same car stopped where it is (parked, engine off).
pub fn parked(car: &VehicleState) -> VehicleState {
    VehicleState { vel: [0.0; 3], steering: 0, flags: car.flags & !(vflag::ENGINE_ON | vflag::HORN | vflag::SIREN), ..*car }
}

/// The look bot number `bot` sends: different for each bot, the same every time, so whoever gets
/// it can check it arrived intact.
pub fn ped_looks_for(bot: usize) -> PedLooks {
    let items = vec![(3u64 << 32) | bot as u64, (4u64 << 32) | 1, (11u64 << 32) | (bot as u64 % 5)];
    let outfit = 100 + bot as u32;
    let version = looks_version(std::iter::once(u64::from(outfit)).chain(items.iter().copied()));
    PedLooks { version, outfit, items }
}

/// The health a bot reports, from its seconds in the run (so whoever gets it can check it).
pub fn ped_status_at(elapsed: f32) -> PedStatus {
    PedStatus { health: 100.0 + (elapsed * 7.0).round() % 100.0, max_health: 200.0 }
}

/// The status record sent with a bot car's state, worked out from that state (so whoever gets
/// both can check they belong together). The driver's controls at its end (throttle from the
/// steering, brake from the health, handbrake from the headlights) must come through too.
pub fn veh_status_for(car: &VehicleState) -> VehStatus {
    let mut st = VehStatus {
        have: vstat::ENGINE | vstat::LIGHTS | vstat::SIREN | vstat::STEER | vstat::DAMAGE,
        steer: f32::from(car.steering) / 127.0,
        engine: health_to_u8(f32::from(car.health) / 1000.0),
        body: 255,
        petrol: 255,
        light_state: car.flags & 7,
        ..VehStatus::default()
    };
    st.set_inputs(VehInputs {
        steer: st.steer,
        throttle: f32::from(car.steering / 2) / 127.0,
        brake: f32::from(car.health.rem_euclid(256)) / 255.0,
        handbrake: car.flags & vflag::LIGHTS != 0,
    });
    st
}

/// The look of a bot car, from its model (so it is the same whoever drives it).
pub fn veh_looks_for(model: u64) -> VehLooks {
    let mods = vec![(0, (model & 0xF) as u32), (11, 3), (48, (model % 7) as u32)];
    let livery = (model % 4) as i16;
    // Kit and preset ride at the end of the record: the server must pass them through too.
    let kit = Some(VehKit { kit: 0x4B00_0000 | (model & 0xFF) as u32, preset: (model % 3) as u32 });
    let version = looks_version([model, livery as u64]);
    VehLooks { version, livery, mods, kit }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walkers_stay_in_their_area() {
        let mut rng = Rng::new(3);
        let centre = [100.0, -50.0, 10.0];
        let mut w = Walker::new(centre, 40.0, &mut rng);
        for _ in 0..20_000 {
            w.step(0.05, &mut rng);
            assert!(dist2d(w.pos, centre) <= 40.5, "{:?}", w.pos);
            assert!(w.vel[0].hypot(w.vel[1]) <= RUN_SPEED + 0.01);
        }
    }

    #[test]
    fn a_lap_starts_where_the_car_is_and_faces_where_it_goes() {
        let mut rng = Rng::new(9);
        let car = spawn_car(1, [10.0, 20.0, 5.0], 90.0);
        let mut d = Drive::through(&car, [0.0, 0.0, 0.0], &mut rng);
        let next = d.step(&car, 0.001);
        assert!(dist2d(next.pos, car.pos) < 0.1, "{:?}", next.pos);
        let h = heading_from_quat(next.rot);
        assert!((heading_of(next.vel[0], next.vel[1]) - h).abs() < 0.5);
        // A long drive stays on its circle near the area.
        let mut c = next;
        for _ in 0..10_000 {
            c = d.step(&c, 0.05);
            assert!(dist2d(c.pos, [0.0, 0.0, 0.0]) < 150.0);
        }
    }

    #[test]
    fn looks_are_stable_and_differ_per_bot() {
        assert_eq!(ped_looks_for(2), ped_looks_for(2));
        assert_ne!(ped_looks_for(2), ped_looks_for(3));
        let b = ped_looks_for(1).to_bytes();
        assert_eq!(PedLooks::from_bytes(&b), Some(ped_looks_for(1)));
        assert_eq!(VehLooks::from_bytes(&veh_looks_for(77).to_bytes()), Some(veh_looks_for(77)));
        let car = VehicleState { steering: -40, health: 640, flags: vflag::ENGINE_ON | vflag::LIGHTS, ..VehicleState::default() };
        let st = veh_status_for(&car);
        assert_eq!(VehStatus::from_bytes(&st.to_bytes()), Some(st));
        assert_eq!((st.light_state, st.engine), (3, health_to_u8(0.64)));
        let i = st.inputs().expect("bot cars send their controls");
        assert_eq!((i.throttle, i.handbrake), (-20.0 / 127.0, true));
        assert_eq!(PedStatus::from_bytes(&ped_status_at(3.0).to_bytes()), Some(ped_status_at(3.0)));
    }
}
