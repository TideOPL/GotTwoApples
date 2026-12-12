//! `/vehicle`: spawns a vehicle for the local player and seats them as the driver.
//!
//! The request goes through the vehicle module's own [`VehicleSpawner`], because the engine's
//! async-create completions are drained process-wide and any unknown request is destroyed.
//! Local spawns carry a tag with [`LOCAL_SPAWN_TAG_BIT`] set, so completions are routed here
//! instead of being treated as a remote vehicle's net ID. Once the player drives it, the normal
//! local-vehicle sync replicates it to everyone. Spawning again deletes the previous one.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use gottwoapples_game::entity::GameThread;
use gottwoapples_game::mem::{PoolSlab, USER_MIN_ADDR};
use gottwoapples_game::ped::{PedContext, read_local_player};
use gottwoapples_game::rva::RvaTable;
use gottwoapples_game::vehicle::{
    ReleaseOptions, SpawnPurpose, SpawnResult, VehicleLooks, VehicleSpawner, apply_vehicle_looks,
    call_damage_proof, release_vehicle_copy, resolve_driver_seat_idx, spawn_vehicle_copy,
    warp_ped_into_vehicle_seat_raw,
};

/// Set in the spawner tag of every local spawn (remote copies use their 32-bit net ID).
pub const LOCAL_SPAWN_TAG_BIT: u64 = 1 << 63;
/// Longest wait for the engine to create the vehicle.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(12);
/// Ticks spent trying to seat the player before giving up.
const MAX_SEAT_TRIES: u32 = 30;
/// How far ahead a vehicle spawns when the player is already in one.
const AHEAD_WHEN_DRIVING_M: f32 = 7.0;

/// Whether a spawner tag belongs to a `/vehicle` spawn.
pub const fn is_local_tag(tag: u64) -> bool {
    tag & LOCAL_SPAWN_TAG_BIT != 0
}

/// A `/vehicle` request from the chat command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSpawnRequest {
    pub model: u64,
    /// Shown in chat, e.g. "Police Buffalo".
    pub label: String,
    /// Preset to apply after spawning (police livery etc.), `0` for none.
    pub preset: u32,
}

static REQUEST: Mutex<Option<LocalSpawnRequest>> = Mutex::new(None);

/// Queues a `/vehicle` spawn for the vehicle module's next game tick (replacing an unstarted one).
pub fn request(req: LocalSpawnRequest) {
    *REQUEST.lock().unwrap_or_else(|e| e.into_inner()) = Some(req);
}

fn take_request() -> Option<LocalSpawnRequest> {
    REQUEST.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn say(text: &str) {
    crate::chat::push_system_line(text, Instant::now());
}

#[derive(Debug)]
struct Inflight {
    tag: u64,
    req: LocalSpawnRequest,
    started: Instant,
}

#[derive(Debug)]
struct Seating {
    veh: u64,
    req: LocalSpawnRequest,
    tries: u32,
}

/// The local player's `/vehicle` spawns: at most one in flight, and the last one spawned.
#[derive(Debug, Default)]
pub struct LocalSpawner {
    seq: u32,
    inflight: Option<Inflight>,
    seating: Option<Seating>,
    last_spawned: Option<u64>,
}

/// Rotation quaternion `[x, y, z, w]` for a heading in degrees (game heading: 0 = +Y).
pub fn heading_quat(heading_deg: f32) -> [f32; 4] {
    let (s, c) = (heading_deg.to_radians() * 0.5).sin_cos();
    [0.0, 0.0, s, c]
}

/// Where a spawned vehicle goes: on the player, or ahead of them when they're in a vehicle.
pub fn spawn_spot(pos: [f32; 3], heading_deg: f32, in_vehicle: bool) -> [f32; 3] {
    if !in_vehicle {
        return pos;
    }
    let (s, c) = heading_deg.to_radians().sin_cos();
    [
        pos[0] - s * AHEAD_WHEN_DRIVING_M,
        pos[1] + c * AHEAD_WHEN_DRIVING_M,
        pos[2] + 0.5,
    ]
}

impl LocalSpawner {
    /// Starts a queued request, times out a stuck one, and seats the player in a new vehicle.
    pub fn step(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        veh_slab: Option<&PoolSlab>,
        spawner: &mut VehicleSpawner,
        now: Instant,
    ) {
        if let Some(inf) = &self.inflight
            && now.saturating_duration_since(inf.started) > SPAWN_TIMEOUT
        {
            say(&format!("The {} didn't spawn; try again.", inf.req.label));
            self.inflight = None;
        }
        if self.inflight.is_none()
            && self.seating.is_none()
            && let Some(req) = take_request()
        {
            self.start(gt, base, rvas, veh_slab, spawner, req, now);
        }
        self.step_seating(gt, base, rvas, veh_slab);
    }

    #[allow(clippy::too_many_arguments)]
    fn start(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        veh_slab: Option<&PoolSlab>,
        spawner: &mut VehicleSpawner,
        req: LocalSpawnRequest,
        now: Instant,
    ) {
        let ctx = PedContext::new(base, rvas, None, veh_slab);
        let Some(player) = read_local_player(gt, &ctx) else {
            say("No player to spawn a vehicle for right now.");
            return;
        };
        if player.max_health > 0.0 && player.health <= 0.0 {
            say("You can't spawn a vehicle while dead.");
            return;
        }
        let pos = spawn_spot(player.pos, player.heading_deg, player.vehicle_ptr != 0);
        self.seq = self.seq.wrapping_add(1);
        let tag = LOCAL_SPAWN_TAG_BIT | u64::from(self.seq);
        let result = spawn_vehicle_copy(
            gt,
            base,
            rvas,
            veh_slab,
            spawner,
            tag,
            req.model,
            pos,
            heading_quat(player.heading_deg),
            SpawnPurpose::Player,
        );
        match result {
            SpawnResult::PendingAsync { .. } | SpawnResult::PendingCheatFallback { .. } => {
                self.inflight = Some(Inflight {
                    tag,
                    req,
                    started: now,
                });
            }
            SpawnResult::SpawnedImmediate { entity, .. } => self.begin_seating(gt, base, rvas, veh_slab, entity, req),
            SpawnResult::Failed { .. } => say(&format!(
                "Couldn't spawn the {}; that model may not be in this game build.",
                req.label
            )),
        }
    }

    /// Handles a spawner completion for `tag`. Returns `false` if the tag isn't ours.
    pub fn on_spawned(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        veh_slab: Option<&PoolSlab>,
        tag: u64,
        entity: u64,
    ) -> bool {
        if !is_local_tag(tag) {
            return false;
        }
        match self.inflight.take() {
            Some(inf) if inf.tag == tag => self.begin_seating(gt, base, rvas, veh_slab, entity, inf.req),
            other => {
                // A spawn we stopped waiting for: don't leave it standing around.
                self.inflight = other;
                let _ = release_vehicle_copy(gt, base, rvas, veh_slab, entity, &ReleaseOptions::default());
            }
        }
        true
    }

    /// Handles a failed spawn for `tag`. Returns `false` if the tag isn't ours.
    pub fn on_failed(&mut self, tag: u64) -> bool {
        if !is_local_tag(tag) {
            return false;
        }
        if let Some(inf) = self.inflight.take_if(|inf| inf.tag == tag) {
            say(&format!(
                "Couldn't spawn the {}; that model may not be in this game build.",
                inf.req.label
            ));
        }
        true
    }

    fn begin_seating(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        veh_slab: Option<&PoolSlab>,
        veh: u64,
        req: LocalSpawnRequest,
    ) {
        if (veh as usize) < USER_MIN_ADDR {
            say(&format!("Couldn't spawn the {}.", req.label));
            return;
        }
        // Spawned copies are damage-proof and locked to AI; a player's own car isn't.
        let _ = call_damage_proof(gt, base, rvas, veh_slab, veh, false);
        if req.preset != 0 {
            let looks = VehicleLooks {
                preset: req.preset,
                ..VehicleLooks::default()
            };
            let _ = apply_vehicle_looks(gt, base, rvas, veh_slab, veh, &looks, true);
        }
        self.seating = Some(Seating { veh, req, tries: 0 });
    }

    fn step_seating(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, veh_slab: Option<&PoolSlab>) {
        let Some(seat) = self.seating.as_mut() else {
            return;
        };
        let ctx = PedContext::new(base, rvas, None, veh_slab);
        let player = read_local_player(gt, &ctx);
        if player.as_ref().is_some_and(|p| p.vehicle_ptr == seat.veh) {
            let veh = seat.veh;
            let label = std::mem::take(&mut seat.req.label);
            self.seating = None;
            self.replace_previous(gt, base, rvas, veh_slab, veh);
            say(&format!("Spawned a {label}."));
            return;
        }
        seat.tries += 1;
        if seat.tries > MAX_SEAT_TRIES {
            let veh = seat.veh;
            let label = std::mem::take(&mut seat.req.label);
            self.seating = None;
            self.replace_previous(gt, base, rvas, veh_slab, veh);
            say(&format!("Spawned a {label}, but couldn't put you in it."));
            return;
        }
        if let Some(p) = player {
            let driver = resolve_driver_seat_idx(gt, base, rvas, veh_slab, seat.veh);
            let _ = warp_ped_into_vehicle_seat_raw(gt, base, rvas, veh_slab, p.entity, seat.veh, driver.max(0));
        }
    }

    /// Remembers `veh` as the player's spawned vehicle and deletes the one before it.
    fn replace_previous(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable, veh_slab: Option<&PoolSlab>, veh: u64) {
        if let Some(prev) = self.last_spawned.replace(veh)
            && prev != veh
        {
            let opts = ReleaseOptions {
                local_current_vehicle: Some(veh),
                ..ReleaseOptions::default()
            };
            let _ = release_vehicle_copy(gt, base, rvas, veh_slab, prev, &opts);
        }
    }

    /// Forgets everything (session end); spawned vehicles stay in the world.
    pub fn reset(&mut self) {
        *self = Self::default();
        let _ = take_request();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_tags_never_look_like_net_ids() {
        assert!(is_local_tag(LOCAL_SPAWN_TAG_BIT | 1));
        assert!(!is_local_tag(u64::from(u32::MAX)));
        assert!(!is_local_tag(0x0001_0005));
    }

    #[test]
    fn heading_quat_faces_the_heading() {
        let q = heading_quat(90.0);
        let (_, fwd, _) = gottwoapples_game::vehicle::basis_from_quat(q);
        assert!((fwd[0] + 1.0).abs() < 1e-5 && fwd[1].abs() < 1e-5, "{fwd:?}");
        let ahead = spawn_spot([0.0, 0.0, 10.0], 0.0, true);
        assert!(ahead[1] > 6.0 && ahead[0].abs() < 1e-4);
        assert_eq!(spawn_spot([1.0, 2.0, 3.0], 45.0, false), [1.0, 2.0, 3.0]);
    }

    #[test]
    fn a_new_request_replaces_an_unstarted_one() {
        let _ = take_request();
        let req = |m: u64| LocalSpawnRequest {
            model: m,
            label: "x".into(),
            preset: 0,
        };
        request(req(1));
        request(req(2));
        assert_eq!(take_request().map(|r| r.model), Some(2));
        assert_eq!(take_request(), None);
    }
}
