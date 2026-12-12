//! `/changemodel`: moves the local player into a new ped of another model.
//!
//! The sequence is the old GotTwoApples Trainer's skin swap (`TideTrainer-pr`, `src/hook.rs`
//! `finish_ped_spawn_now`, role 5), which was used in game with these same `rvas.json`
//! functions: stream the model, create a ped where the player stands, dress it, hand player
//! control to it with `change_player_ped(old, new, 0, 1)`, run the post-swap refreshes, then
//! destroy the old ped. The first swap remembers the original model and outfit for `restore`.
//! Other players see the change through the normal `model_hash` sync.

use super::rvas::{Mat44, PedCreationParams};
use super::{
    GameModelOps, LocalPedState, ModelPoll, ModelRequestBook, PedContext, clear_ped_tasks,
    dress_metaped, read_entity_field, read_local_player, read_ped_looks, resolve_rva,
};
use crate::entity::{GameThread, get_script_handle};
use crate::mem::{USER_MIN_ADDR, veh_read};

/// Longest wait for a model to stream in before giving up.
pub const SWAP_MODEL_TIMEOUT_MS: f64 = 10_000.0;

/// Why a model change didn't happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapError {
    /// No local player ped (loading screen, menu).
    NoPlayer,
    /// The player is in a vehicle (the game can't move control while seated).
    InVehicle,
    /// The player is dead.
    Dead,
    /// The model isn't in this game build.
    ModelInvalid,
    /// The model didn't stream in in time.
    ModelTimeout,
    /// The streaming queue is full; try again.
    Busy,
    /// The game refused to create the ped.
    CreateFailed,
    /// The game refused to move control to the new ped.
    SwapRefused,
    /// `restore` without having changed model.
    NothingToRestore,
    /// A required `rvas.json` function is missing.
    MissingRva(&'static str),
}

impl SwapError {
    /// Chat text for the player.
    pub const fn message(self) -> &'static str {
        match self {
            Self::NoPlayer => "No player to change right now.",
            Self::InVehicle => "Get out of the vehicle first.",
            Self::Dead => "You can't change model while dead.",
            Self::ModelInvalid => "That model isn't in this game build.",
            Self::ModelTimeout => "The model took too long to load; try again.",
            Self::Busy => "The game is busy loading models; try again in a moment.",
            Self::CreateFailed => "The game couldn't create that model.",
            Self::SwapRefused => "The game refused the model change.",
            Self::NothingToRestore => "You're already your own character.",
            Self::MissingRva(_) => "Model change isn't supported by this game build's rvas.json.",
        }
    }
}

/// The player's own look, saved before the first model change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OriginalLook {
    pub model_key: u64,
    pub outfit_hash: u32,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    key: u64,
    outfit: u32,
    started_ms: f64,
    /// Restoring out of a dead borrowed ped (so the death flow doesn't run on it).
    allow_dead: bool,
}

/// Runs one model change at a time across game ticks.
#[derive(Debug)]
pub struct PlayerSwap {
    models: ModelRequestBook,
    pending: Option<Pending>,
    original: Option<OriginalLook>,
}

impl Default for PlayerSwap {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerSwap {
    pub fn new() -> Self {
        Self {
            models: ModelRequestBook::new(4, SWAP_MODEL_TIMEOUT_MS),
            pending: None,
            original: None,
        }
    }

    /// A change is waiting for its model.
    pub const fn is_busy(&self) -> bool {
        self.pending.is_some()
    }

    /// The saved original look, once the player has changed model.
    pub const fn original(&self) -> Option<OriginalLook> {
        self.original
    }

    /// Whether the local player currently wears another model than their own.
    pub fn is_changed(&self, gt: &GameThread, ctx: &PedContext<'_>) -> bool {
        self.original.is_some_and(|o| {
            read_local_player(gt, ctx).is_some_and(|p| p.model_hash != 0 && p.model_hash != o.model_key)
        })
    }

    /// Starts changing the local player to the model `key`.
    pub fn start(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        key: u64,
        now_ms: f64,
    ) -> Result<(), SwapError> {
        let player = check_player(gt, ctx, false)?;
        if self.original.is_none() {
            let outfit = read_ped_looks(gt, ctx, player.entity).map_or(0, |l| l.outfit_hash);
            self.original = Some(OriginalLook {
                model_key: player.model_hash,
                outfit_hash: outfit,
            });
        }
        self.pending = Some(Pending {
            key,
            outfit: 0,
            started_ms: now_ms,
            allow_dead: false,
        });
        Ok(())
    }

    /// Starts changing the local player back to their own model and outfit. With `allow_dead`
    /// it also works on a dead borrowed ped, so the player gets their own character back.
    pub fn start_restore(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        now_ms: f64,
        allow_dead: bool,
    ) -> Result<(), SwapError> {
        let Some(orig) = self.original else {
            return Err(SwapError::NothingToRestore);
        };
        let player = check_player(gt, ctx, allow_dead)?;
        if player.model_hash == orig.model_key {
            return Err(SwapError::NothingToRestore);
        }
        self.pending = Some(Pending {
            key: orig.model_key,
            outfit: orig.outfit_hash,
            started_ms: now_ms,
            allow_dead,
        });
        Ok(())
    }

    /// Advances a pending change: `None` while the model loads, then the result (the new ped).
    pub fn poll(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        now_ms: f64,
    ) -> Option<Result<u64, SwapError>> {
        let p = self.pending?;
        let mut ops = GameModelOps::new(gt, ctx);
        let _ = self.models.reap(now_ms, &mut ops);
        let mid = match self.models.poll_or_request(p.key, now_ms, &mut ops) {
            ModelPoll::Ready(mid) => mid,
            ModelPoll::Loading { .. } if now_ms - p.started_ms < SWAP_MODEL_TIMEOUT_MS => {
                return None;
            }
            ModelPoll::Loading { .. } => return Some(self.finish(gt, ctx, Err(SwapError::ModelTimeout))),
            ModelPoll::InvalidModel => return Some(self.finish(gt, ctx, Err(SwapError::ModelInvalid))),
            ModelPoll::QueueFull => return Some(self.finish(gt, ctx, Err(SwapError::Busy))),
        };
        let result =
            check_player(gt, ctx, p.allow_dead).and_then(|_| swap_local_player(gt, ctx, mid, p.outfit));
        Some(self.finish(gt, ctx, result))
    }

    /// Forgets a pending change without touching the game (no game thread at hand); its
    /// streaming request is released on the next poll.
    pub fn drop_pending(&mut self) {
        self.pending = None;
    }

    /// Drops a pending change and releases streaming requests (session end).
    pub fn cancel(&mut self, gt: &GameThread, ctx: &PedContext<'_>) {
        self.pending = None;
        let mut ops = GameModelOps::new(gt, ctx);
        let _ = self.models.release_all(&mut ops);
    }

    fn finish(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        result: Result<u64, SwapError>,
    ) -> Result<u64, SwapError> {
        self.pending = None;
        let mut ops = GameModelOps::new(gt, ctx);
        let _ = self.models.release_all(&mut ops);
        result
    }
}

fn check_player(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    allow_dead: bool,
) -> Result<LocalPedState, SwapError> {
    let p = read_local_player(gt, ctx).ok_or(SwapError::NoPlayer)?;
    if (p.entity as usize) < USER_MIN_ADDR {
        return Err(SwapError::NoPlayer);
    }
    if !p.on_foot || p.vehicle_ptr != 0 {
        return Err(SwapError::InVehicle);
    }
    if !allow_dead && p.max_health > 0.0 && p.health <= 0.0 {
        return Err(SwapError::Dead);
    }
    Ok(p)
}

fn local_ped(ctx: &PedContext<'_>) -> Option<u64> {
    let addr = ctx.base.checked_add(ctx.rvas.local_player_ped)?;
    if ctx.rvas.local_player_ped == 0 {
        return None;
    }
    veh_read::<u64>(addr as usize).filter(|&p| (p as usize) >= USER_MIN_ADDR)
}

fn rva(ctx: &PedContext<'_>, key: &'static str) -> Result<u64, SwapError> {
    ctx.rvas
        .get(key)
        .filter(|&v| v != 0)
        .ok_or(SwapError::MissingRva(key))
}

/// Calls `ctx.base + off` as `extern "system" fn()`-style pointer of type `F`.
///
/// # Safety
/// `off` must be an `rvas.json` function whose real signature is `F`, called on the game thread.
unsafe fn game_fn<F: Copy>(ctx: &PedContext<'_>, off: u64) -> F {
    debug_assert_eq!(core::mem::size_of::<F>(), core::mem::size_of::<usize>());
    let addr = (ctx.base + off) as usize;
    // SAFETY: the caller guarantees `F` is a function pointer type matching the target.
    unsafe { core::mem::transmute_copy(&addr) }
}

/// Creates a ped of model `mid` where the local player stands and moves control to it.
fn swap_local_player(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    mid: u32,
    outfit: u32,
) -> Result<u64, SwapError> {
    let fn_ctor = resolve_rva(ctx.rvas, "ped_params_ctor", super::rvas::RVA_PED_PARAMS_CTOR);
    let fn_create = resolve_rva(ctx.rvas, "create_ped_direct", super::rvas::RVA_CREATE_PED_DIRECT);
    if ctx.base == 0 || fn_ctor == 0 || fn_create == 0 {
        return Err(SwapError::MissingRva("create_ped_direct"));
    }
    let fn_change = rva(ctx, "change_player_ped")?;
    let old = local_ped(ctx).ok_or(SwapError::NoPlayer)?;
    let player = read_local_player(gt, ctx).ok_or(SwapError::NoPlayer)?;
    let pos = player.pos;

    let (s, c) = player.heading_deg.to_radians().sin_cos();
    #[rustfmt::skip]
    let mat = Mat44([
        c, s, 0.0, 0.0,
        -s, c, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        pos[0], pos[1], pos[2] + 0.04, 0.0,
    ]);
    // SAFETY: verified ped creation pipeline (`ped_params_ctor` + `create_ped_direct`), the same
    // calls `spawn_player_copy` makes, on the game thread.
    let ctor: extern "system" fn(*mut PedCreationParams, *const u32, *const Mat44) -> *mut u8 =
        unsafe { game_fn(ctx, fn_ctor) };
    let create: extern "system" fn(*mut PedCreationParams) -> u64 = unsafe { game_fn(ctx, fn_create) };
    let mut params = PedCreationParams::default();
    let _ = ctor(&mut params, &mid, &mat);
    params.raw[0x00..0x02].copy_from_slice(&1u16.to_le_bytes());
    params.raw[0x04..0x08].copy_from_slice(&7u32.to_le_bytes()); // POPTYPE_MISSION
    params.raw[0x08..0x0A].copy_from_slice(&6u16.to_le_bytes()); // mission owner 6
    params.raw[0x60] = 0;
    params.raw[0x64] = 1;
    params.raw[0x69] = 1;
    let new_ped = create(&mut params);
    if (new_ped as usize) < USER_MIN_ADDR {
        return Err(SwapError::CreateFailed);
    }

    if let Ok(f) = rva(ctx, "set_ped_random_variation") {
        // SAFETY: `set_ped_random_variation(CPed*, u32, u32)`, as in `spawn_player_copy`.
        let f: extern "system" fn(u64, u32, u32) = unsafe { game_fn(ctx, f) };
        f(new_ped, 0, 0);
    }
    if let Ok(f) = rva(ctx, "add_ped_to_world") {
        // SAFETY: `add_ped_to_world(CPed*, u32, u32, u32, u64, u8)`, as in `spawn_player_copy`.
        let f: extern "system" fn(u64, u32, u32, u32, u64, u8) = unsafe { game_fn(ctx, f) };
        f(new_ped, 0, 0, 0, 0, 0);
    }
    // Dressed before it becomes the player: outfit calls refuse the local player ped.
    dress_metaped(gt, ctx, new_ped, outfit);
    reset_alpha(ctx, new_ped);

    clear_ped_tasks(gt, ctx, get_script_handle(gt, ctx.base, ctx.rvas, old));
    if let Ok(f) = rva(ctx, "ped_set_mission_owner") {
        // SAFETY: trainer-verified `ped_set_mission_owner(CPed*, u32)`.
        let f: extern "system" fn(u64, u32) = unsafe { game_fn(ctx, f) };
        f(new_ped, 6);
    }
    // SAFETY: trainer-verified `change_player_ped(CPed* old, CPed* new, u8, u8 replenish) -> u8`.
    let change: extern "system" fn(u64, u64, u8, u8) -> u8 = unsafe { game_fn(ctx, fn_change) };
    let ok = change(old, new_ped, 0, 1) != 0;

    if let Ok(f) = rva(ctx, "post_swap_flag") {
        // SAFETY: trainer-verified `post_swap_flag()`.
        let f: extern "system" fn() = unsafe { game_fn(ctx, f) };
        f();
    }
    if let (Ok(get), Ok(commit)) = (rva(ctx, "get_post_swap_mgr"), rva(ctx, "post_swap_mgr_commit")) {
        // SAFETY: trainer-verified `get_post_swap_mgr() -> mgr` and `post_swap_mgr_commit(mgr)`.
        let get: extern "system" fn() -> u64 = unsafe { game_fn(ctx, get) };
        let mgr = get();
        if (mgr as usize) >= USER_MIN_ADDR {
            let commit: extern "system" fn(u64) = unsafe { game_fn(ctx, commit) };
            commit(mgr);
        }
    }

    if !ok || local_ped(ctx) != Some(new_ped) {
        destroy(ctx, new_ped);
        return Err(SwapError::SwapRefused);
    }

    if let Ok(f) = rva(ctx, "ped_refresh_post_swap")
        && let Some(eid) = read_entity_field::<u32>(ctx.ped_slab, new_ped, ctx.rvas.ped_entity_id)
    {
        // SAFETY: trainer-verified `ped_refresh_post_swap(u32 entity_id)`.
        let f: extern "system" fn(u32) = unsafe { game_fn(ctx, f) };
        f(eid);
    }
    for key in ["replenish_ped_health", "ped_replenish_special_cores"] {
        if let Ok(f) = rva(ctx, key) {
            // SAFETY: trainer-verified `(CPed*)` helpers.
            let f: extern "system" fn(u64) = unsafe { game_fn(ctx, f) };
            f(new_ped);
        }
    }
    reset_alpha(ctx, new_ped);
    destroy(ctx, old);
    Ok(new_ped)
}

fn reset_alpha(ctx: &PedContext<'_>, ped: u64) {
    if let Ok(f) = rva(ctx, "reset_entity_alpha") {
        // SAFETY: `reset_entity_alpha(CEntity*)`, as in `spawn_player_copy`.
        let f: extern "system" fn(u64) = unsafe { game_fn(ctx, f) };
        f(ped);
    }
}

fn destroy(ctx: &PedContext<'_>, ped: u64) {
    if let Ok(f) = rva(ctx, "destroy_entity") {
        // SAFETY: `destroy_entity(CEntity*, u8)`, as in `despawn_player_copy`.
        let f: extern "system" fn(u64, u8) = unsafe { game_fn(ctx, f) };
        f(ped, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_has_a_message() {
        for e in [
            SwapError::NoPlayer,
            SwapError::InVehicle,
            SwapError::Dead,
            SwapError::ModelInvalid,
            SwapError::ModelTimeout,
            SwapError::Busy,
            SwapError::CreateFailed,
            SwapError::SwapRefused,
            SwapError::NothingToRestore,
            SwapError::MissingRva("x"),
        ] {
            assert!(e.message().ends_with('.'));
        }
        let s = PlayerSwap::new();
        assert!(!s.is_busy());
        assert_eq!(s.original(), None);
    }
}
