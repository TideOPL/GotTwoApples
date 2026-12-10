//! Plain entity memory reads over pool slabs and game-thread-only native
//! helpers for GotTwoApples MP.
//!
//! # Thread safety
//! All functions that invoke RAGE engine native/virtual functions require a
//! `&`[`GameThread`] token. Because [`GameThread`] is `!Send` and `!Sync`, the
//! type system enforces that off-thread workers (networking, logging, D3D12
//! Present) cannot accidentally call main-thread-affine engine functions.
//!
//! # Performance
//! Transform, position, and heading reads operate directly on a validated
//! [`PoolSlab`] (~2–3 ns, zero syscalls) and read the standard contiguous
//! 64-byte [`Mat34V`] in a single load. Velocity and teleport helpers use Tier
//! 1/Tier 2 reads instead of `ReadProcessMemory` and accept cached
//! [`ScriptHandle`]s where possible to avoid redundant
//! `GetScriptHandleForEntity` calls (S5 §5.1).

use core::marker::PhantomData;

use crate::mem::{PoolSlab, USER_MIN_ADDR, veh_read, veh_write};
use crate::rva::RvaTable;

/// Zero-sized `!Send + !Sync` token proving execution is currently on the
/// RAGE main simulation thread (inside the game-tick hook).
///
/// Pass `&GameThread` into native-calling helpers such as [`get_script_handle`],
/// [`read_velocity`], [`set_velocity`], [`set_matrix`], and [`teleport_entity`].
#[derive(Debug)]
pub struct GameThread {
    _not_send_sync: PhantomData<*mut ()>,
}

impl GameThread {
    /// Creates a [`GameThread`] proof token for the current call frame.
    ///
    /// # Safety
    /// Must ONLY be called on the game's main simulation thread (e.g. inside
    /// the main-tick hook callback) when RAGE TLS, entity pools, and physics
    /// state are valid for the calling thread.
    #[inline]
    pub const unsafe fn assert_current_thread() -> Self {
        Self {
            _not_send_sync: PhantomData,
        }
    }
}

/// 16-byte-aligned 4-lane float vector matching RAGE `Vec4V` / `Vec4A` ABI.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec4A(pub [f32; 4]);

/// 16-byte-aligned 64-byte `Mat34V` `[right, forward, up, sector_packed_pos]`
/// matching `CEntity` offsets `+0x40..+0x80` and `CEntity::SetMatrix`.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mat34V {
    pub right: [f32; 4],
    pub forward: [f32; 4],
    pub up: [f32; 4],
    pub pos_packed: [u32; 4],
}

/// 16-byte-aligned 128-bit engine script handle (`[u64; 2]`) required by
/// `vmovdqa` entity/task natives.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ScriptHandle(pub [u64; 2]);

impl ScriptHandle {
    /// Returns `true` when any 32-bit GUID lane is `0xFFFF_FFFF` (unsettled
    /// half-built pool slot that faults `DOES_ENTITY_EXIST` / `HandleTo*`).
    #[inline]
    pub fn has_unsettled_guid_lane(self) -> bool {
        let lanes = [
            self.0[0] as u32,
            (self.0[0] >> 32) as u32,
            self.0[1] as u32,
            (self.0[1] >> 32) as u32,
        ];
        lanes.contains(&u32::MAX)
    }

    /// Returns `true` when the handle is non-zero and has no unsettled lanes.
    #[inline]
    pub fn is_valid(self) -> bool {
        (self.0[0] != 0 || self.0[1] != 0) && !self.has_unsettled_guid_lane()
    }
}

/// Unpacked world-space entity transform read from `CEntity`'s `Mat34V`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EntityTransform {
    /// Right basis vector (+X local).
    pub right: [f32; 3],
    /// Forward basis vector (+Y local).
    pub forward: [f32; 3],
    /// Up basis vector (+Z local).
    pub up: [f32; 3],
    /// Unpacked world-space position `[x, y, z]` in meters.
    pub pos: [f32; 3],
}

impl EntityTransform {
    /// RAGE/GTA native heading in radians (`(-forward.x).atan2(forward.y)`),
    /// CCW from +Y (North = `0`, West = `+π/2`).
    #[inline]
    pub fn heading_rad(&self) -> f32 {
        heading_rad_from_forward(self.forward)
    }

    /// RAGE/GTA native heading in degrees `[0.0, 360.0)`, CCW from +Y.
    #[inline]
    pub fn heading_deg(&self) -> f32 {
        heading_deg_from_forward(self.forward)
    }

    /// Compass bearing in degrees `[0.0, 360.0)`, CW from North (`0 = N, 90 = E`).
    #[inline]
    pub fn compass_deg(&self) -> f32 {
        compass_deg_from_forward(self.forward)
    }

    /// Converts this transform into an aligned 64-byte [`Mat34V`].
    #[inline]
    pub fn to_mat34v(&self) -> Mat34V {
        Mat34V {
            right: [self.right[0], self.right[1], self.right[2], 0.0],
            forward: [self.forward[0], self.forward[1], self.forward[2], 0.0],
            up: [self.up[0], self.up[1], self.up[2], 0.0],
            pos_packed: pack_sector_pos(self.pos),
        }
    }
}

/// Unpacks RAGE's 16-byte 32m sector position
/// `[f32 local_x, f32 local_y, f32 world_z, i16 sector_x | (i16 sector_y << 16)]`
/// into `[world_x, world_y, world_z]`.
#[inline]
pub fn unpack_sector_pos(raw: [u32; 4]) -> [f32; 3] {
    let lx = f32::from_bits(raw[0]);
    let ly = f32::from_bits(raw[1]);
    let z = f32::from_bits(raw[2]);
    let sec_x = (raw[3] & 0xFFFF) as u16 as i16;
    let sec_y = ((raw[3] >> 16) & 0xFFFF) as u16 as i16;
    [
        lx + f32::from(sec_x) * 32.0,
        ly + f32::from(sec_y) * 32.0,
        z,
    ]
}

/// Packs `[world_x, world_y, world_z]` into RAGE's exact 16-byte 32m sector
/// position representation.
#[inline]
pub fn pack_sector_pos(world: [f32; 3]) -> [u32; 4] {
    let sec_x = (world[0] / 32.0).floor().clamp(-32_000.0, 32_000.0) as i16;
    let sec_y = (world[1] / 32.0).floor().clamp(-32_000.0, 32_000.0) as i16;
    let lx = world[0] - f32::from(sec_x) * 32.0;
    let ly = world[1] - f32::from(sec_y) * 32.0;
    let packed_sec = u32::from(sec_x as u16) | (u32::from(sec_y as u16) << 16);
    [lx.to_bits(), ly.to_bits(), world[2].to_bits(), packed_sec]
}

/// Computes the RAGE/GTA native heading in radians from a forward vector
/// (`(-forward[0]).atan2(forward[1])`), matching `CPed::TeleportInner`.
#[inline]
pub fn heading_rad_from_forward(forward: [f32; 3]) -> f32 {
    (-forward[0]).atan2(forward[1])
}

/// Computes the RAGE/GTA native heading in degrees `[0.0, 360.0)` from a
/// forward vector (CCW from +Y).
#[inline]
pub fn heading_deg_from_forward(forward: [f32; 3]) -> f32 {
    heading_rad_from_forward(forward)
        .to_degrees()
        .rem_euclid(360.0)
}

/// Computes a compass bearing in degrees `[0.0, 360.0)` from a forward vector
/// (CW from North: `0 = N, 90 = E, 180 = S, 270 = W`).
#[inline]
pub fn compass_deg_from_forward(forward: [f32; 3]) -> f32 {
    forward[0]
        .atan2(forward[1])
        .to_degrees()
        .rem_euclid(360.0)
}

#[inline]
fn validate_transform(
    right: [f32; 3],
    forward: [f32; 3],
    up: [f32; 3],
    pos: [f32; 3],
) -> Option<EntityTransform> {
    if !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0)
        || !forward.iter().all(|v| v.is_finite() && v.abs() <= 2.0)
        || !right.iter().all(|v| v.is_finite() && v.abs() <= 2.0)
        || !up.iter().all(|v| v.is_finite() && v.abs() <= 2.0)
    {
        return None;
    }
    Some(EntityTransform {
        right,
        forward,
        up,
        pos,
    })
}

// ---------------------------------------------------------------------------
// Tier 1 (PoolSlab) entity reads — zero syscalls, ~2–3 ns
// ---------------------------------------------------------------------------

/// Reads an entity's full `[right, forward, up, world_pos]` transform from a
/// validated [`PoolSlab`] (~3 ns, zero syscalls).
///
/// Uses a single contiguous 64-byte [`Mat34V`] load whenever the RVA offsets
/// are at their standard contiguous layout (`+0x40/+0x50/+0x60/+0x70`).
#[inline]
pub fn read_matrix_in_slab(
    slab: &PoolSlab,
    ent: usize,
    rvas: &RvaTable,
) -> Option<EntityTransform> {
    if rvas.ped_forward_vec == rvas.ped_right_vec + 0x10
        && rvas.ped_up_vec == rvas.ped_right_vec + 0x20
        && rvas.ped_pos_packed == rvas.ped_right_vec + 0x30
    {
        let mat = slab.read_field_in_entity::<Mat34V>(ent, rvas.ped_right_vec as usize)?;
        let pos = unpack_sector_pos(mat.pos_packed);
        return validate_transform(
            [mat.right[0], mat.right[1], mat.right[2]],
            [mat.forward[0], mat.forward[1], mat.forward[2]],
            [mat.up[0], mat.up[1], mat.up[2]],
            pos,
        );
    }

    let right = slab.read_field_in_entity::<[f32; 3]>(ent, rvas.ped_right_vec as usize)?;
    let fwd = slab.read_field_in_entity::<[f32; 3]>(ent, rvas.ped_forward_vec as usize)?;
    let up = slab.read_field_in_entity::<[f32; 3]>(ent, rvas.ped_up_vec as usize)?;
    let raw_pos = slab.read_field_in_entity::<[u32; 4]>(ent, rvas.ped_pos_packed as usize)?;
    validate_transform(right, fwd, up, unpack_sector_pos(raw_pos))
}

/// Reads an entity's unpacked world position `[x, y, z]` from a validated
/// [`PoolSlab`] (~2 ns, zero syscalls).
#[inline]
pub fn read_position_in_slab(slab: &PoolSlab, ent: usize, rvas: &RvaTable) -> Option<[f32; 3]> {
    let raw_pos = slab.read_field_in_entity::<[u32; 4]>(ent, rvas.ped_pos_packed as usize)?;
    let pos = unpack_sector_pos(raw_pos);
    pos.iter()
        .all(|v| v.is_finite() && v.abs() < 100_000.0)
        .then_some(pos)
}

/// Reads an entity's RAGE native heading in radians from a validated
/// [`PoolSlab`] (~2 ns, zero syscalls).
#[inline]
pub fn read_heading_rad_in_slab(slab: &PoolSlab, ent: usize, rvas: &RvaTable) -> Option<f32> {
    let fwd = slab.read_field_in_entity::<[f32; 3]>(ent, rvas.ped_forward_vec as usize)?;
    if !fwd.iter().all(|v| v.is_finite() && v.abs() <= 2.0) {
        return None;
    }
    Some(heading_rad_from_forward(fwd))
}

/// Reads an entity's RAGE native heading in degrees `[0.0, 360.0)` from a
/// validated [`PoolSlab`] (~2 ns, zero syscalls).
#[inline]
pub fn read_heading_deg_in_slab(slab: &PoolSlab, ent: usize, rvas: &RvaTable) -> Option<f32> {
    read_heading_rad_in_slab(slab, ent, rvas).map(|r| r.to_degrees().rem_euclid(360.0))
}

// ---------------------------------------------------------------------------
// Tier 2 (VEH) fallback reads for entities without a slab handle
// ---------------------------------------------------------------------------

/// Tier 2 VEH-guarded transform read for an arbitrary entity pointer (e.g.
/// local player ped before resolving its slab). Zero syscalls.
#[inline]
pub fn read_matrix_veh(ent: usize, rvas: &RvaTable) -> Option<EntityTransform> {
    if ent < USER_MIN_ADDR {
        return None;
    }
    if rvas.ped_forward_vec == rvas.ped_right_vec + 0x10
        && rvas.ped_up_vec == rvas.ped_right_vec + 0x20
        && rvas.ped_pos_packed == rvas.ped_right_vec + 0x30
    {
        let mat = veh_read::<Mat34V>(ent.checked_add(rvas.ped_right_vec as usize)?)?;
        let pos = unpack_sector_pos(mat.pos_packed);
        return validate_transform(
            [mat.right[0], mat.right[1], mat.right[2]],
            [mat.forward[0], mat.forward[1], mat.forward[2]],
            [mat.up[0], mat.up[1], mat.up[2]],
            pos,
        );
    }

    let right = veh_read::<[f32; 3]>(ent.checked_add(rvas.ped_right_vec as usize)?)?;
    let fwd = veh_read::<[f32; 3]>(ent.checked_add(rvas.ped_forward_vec as usize)?)?;
    let up = veh_read::<[f32; 3]>(ent.checked_add(rvas.ped_up_vec as usize)?)?;
    let raw_pos = veh_read::<[u32; 4]>(ent.checked_add(rvas.ped_pos_packed as usize)?)?;
    validate_transform(right, fwd, up, unpack_sector_pos(raw_pos))
}

/// Tier 2 VEH-guarded position read for an arbitrary entity pointer.
#[inline]
pub fn read_position_veh(ent: usize, rvas: &RvaTable) -> Option<[f32; 3]> {
    if ent < USER_MIN_ADDR {
        return None;
    }
    let raw_pos = veh_read::<[u32; 4]>(ent.checked_add(rvas.ped_pos_packed as usize)?)?;
    let pos = unpack_sector_pos(raw_pos);
    pos.iter()
        .all(|v| v.is_finite() && v.abs() < 100_000.0)
        .then_some(pos)
}

/// Tier 2 VEH-guarded RAGE heading read (radians) for an arbitrary entity pointer.
#[inline]
pub fn read_heading_rad_veh(ent: usize, rvas: &RvaTable) -> Option<f32> {
    if ent < USER_MIN_ADDR {
        return None;
    }
    let fwd = veh_read::<[f32; 3]>(ent.checked_add(rvas.ped_forward_vec as usize)?)?;
    if !fwd.iter().all(|v| v.is_finite() && v.abs() <= 2.0) {
        return None;
    }
    Some(heading_rad_from_forward(fwd))
}

// ---------------------------------------------------------------------------
// Game-thread-only native & virtual helpers (guarded by `&GameThread`)
// ---------------------------------------------------------------------------

/// Resolves a 16-byte-aligned engine [`ScriptHandle`] for any live `CPed*`,
/// `CVehicle*`, or `CObject*`.
///
/// Must only be called on the game thread (`&GameThread`). Cache the returned
/// handle per copy entity (paired with its [`crate::pools::EntityKey`]) to
/// avoid repeated registry lookups each frame.
pub fn get_script_handle(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ent: u64,
) -> Option<ScriptHandle> {
    if base == 0 || (ent as usize) < USER_MIN_ADDR || rvas.fn_get_script_handle_for_entity == 0 {
        return None;
    }
    let mut handle = ScriptHandle::default();
    // SAFETY: verified 3-arg `GetScriptHandleForEntity(CEntity*, *mut ScriptHandle, mode=2)`
    // invoked strictly on the main simulation thread (`_gt: &GameThread`).
    let get_h: extern "system" fn(u64, *mut ScriptHandle, u32) =
        unsafe { core::mem::transmute((base + rvas.fn_get_script_handle_for_entity) as usize) };
    get_h(ent, &mut handle, 2);
    handle.is_valid().then_some(handle)
}

/// Reads an entity's world-space velocity `[vx, vy, vz]` in m/s using a
/// previously cached [`ScriptHandle`] via `ENTITY::GET_ENTITY_SPEED_VECTOR`.
///
/// Must only be called on the game thread (`&GameThread`).
pub fn read_velocity_with_handle(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: ScriptHandle,
) -> Option<[f32; 3]> {
    if base == 0 || rvas.fn_get_entity_speed_vector == 0 || !handle.is_valid() {
        return None;
    }
    let mut out = Vec4A([0.0; 4]);
    // SAFETY: verified 3-arg `ENTITY::GET_ENTITY_SPEED_VECTOR(*mut Vec4A, *const ScriptHandle, 0)`
    // invoked strictly on the main simulation thread (`_gt: &GameThread`).
    let f: extern "system" fn(*mut Vec4A, *const ScriptHandle, u8) =
        unsafe { core::mem::transmute((base + rvas.fn_get_entity_speed_vector) as usize) };
    f(&mut out, &handle, 0);
    if out.0[0].is_finite() && out.0[1].is_finite() && out.0[2].is_finite() {
        Some([out.0[0], out.0[1], out.0[2]])
    } else {
        None
    }
}

/// Reads an entity's live world-space velocity `[vx, vy, vz]` in m/s via
/// `GetScriptHandleForEntity` + `ENTITY::GET_ENTITY_SPEED_VECTOR`.
///
/// S5 does not identify a direct component offset for entity velocity, so this
/// uses the verified native path. Prefer [`read_velocity_with_handle`] when
/// caching script handles per entity. Must only be called on the game thread.
pub fn read_velocity(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ent: u64,
) -> Option<[f32; 3]> {
    let handle = get_script_handle(gt, base, rvas, ent)?;
    read_velocity_with_handle(gt, base, rvas, handle)
}

/// Sets an entity's 3D velocity `[vx, vy, vz]` in m/s using a cached
/// [`ScriptHandle`] via `ENTITY::SET_ENTITY_VELOCITY`.
///
/// Returns `true` if the native was invoked. Must only be called on the game
/// thread (`&GameThread`).
pub fn set_velocity_with_handle(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: ScriptHandle,
    vel: [f32; 3],
) -> bool {
    if base == 0
        || rvas.fn_set_entity_velocity_h == 0
        || !handle.is_valid()
        || !vel.iter().all(|v| v.is_finite())
    {
        return false;
    }
    let v = Vec4A([vel[0], vel[1], vel[2], 0.0]);
    // SAFETY: verified 2-arg `ENTITY::SET_ENTITY_VELOCITY(*const ScriptHandle, *const Vec4A)`
    // invoked strictly on the main simulation thread (`_gt: &GameThread`).
    let f: extern "system" fn(*const ScriptHandle, *const Vec4A) =
        unsafe { core::mem::transmute((base + rvas.fn_set_entity_velocity_h) as usize) };
    f(&handle, &v);
    true
}

/// Sets an entity's 3D physics velocity via `ENTITY::SET_ENTITY_VELOCITY`
/// (`set_entity_velocity_h`), with fallback to legacy 4-arg
/// `set_entity_velocity(ph_inst, ent_id, &Vec4A, 1)` for vehicles.
///
/// Uses Tier 1 (`slab`, when provided) or Tier 2 (`veh_read`) to read
/// `entity_ph_inst` and `ped_entity_id` with zero syscalls. Must only be called
/// on the game thread (`&GameThread`).
pub fn set_velocity(
    gt: &GameThread,
    slab: Option<&PoolSlab>,
    base: u64,
    rvas: &RvaTable,
    ent: u64,
    cached_handle: Option<ScriptHandle>,
    vel: [f32; 3],
) -> bool {
    if base == 0 || (ent as usize) < USER_MIN_ADDR || !vel.iter().all(|v| v.is_finite()) {
        return false;
    }
    if rvas.fn_set_entity_velocity_h != 0 {
        let handle = cached_handle.or_else(|| get_script_handle(gt, base, rvas, ent));
        if let Some(h) = handle {
            return set_velocity_with_handle(gt, base, rvas, h, vel);
        }
    }
    if rvas.fn_set_entity_velocity == 0 {
        return false;
    }
    let ent_u = ent as usize;
    let ph_inst = match slab {
        Some(s) => s.read_field_in_entity::<u64>(ent_u, rvas.entity_ph_inst as usize),
        None => ent_u
            .checked_add(rvas.entity_ph_inst as usize)
            .and_then(veh_read::<u64>),
    };
    let ent_id = match slab {
        Some(s) => s.read_field_in_entity::<u32>(ent_u, rvas.ped_entity_id as usize),
        None => ent_u
            .checked_add(rvas.ped_entity_id as usize)
            .and_then(veh_read::<u32>),
    };
    let (Some(ph_inst), Some(ent_id)) = (ph_inst, ent_id) else {
        return false;
    };
    if (ph_inst as usize) < USER_MIN_ADDR {
        return false;
    }
    let v = Vec4A([vel[0], vel[1], vel[2], 0.0]);
    // SAFETY: verified legacy 4-arg `SetEntityVelocity(ph_inst, ent_id, *const Vec4A, 1)`
    // invoked strictly on the main simulation thread (`_gt: &GameThread`).
    let f: extern "system" fn(u64, u32, *const Vec4A, u8) =
        unsafe { core::mem::transmute((base + rvas.fn_set_entity_velocity) as usize) };
    f(ph_inst, ent_id, &v, 1);
    true
}

/// Directly calls virtual `CEntity::SetMatrix(ent, mat, bUpdatePhys=1, bUpdateWorldMatrix=1, bWarp)`.
///
/// Reads `vtable` and `vtable + 0x170` via Tier 1/2 (zero syscalls) without
/// re-reading the entity's existing matrix. Must only be called on the game
/// thread (`&GameThread`).
pub fn set_matrix(
    _gt: &GameThread,
    slab: Option<&PoolSlab>,
    ent: u64,
    mat: &Mat34V,
    warp: bool,
) -> bool {
    let ent_u = ent as usize;
    if ent_u < USER_MIN_ADDR {
        return false;
    }
    let vtable = match slab {
        Some(s) => s.read_field_in_entity::<u64>(ent_u, 0),
        None => veh_read::<u64>(ent_u),
    };
    let Some(vt) = vtable.filter(|&v| (v as usize) >= USER_MIN_ADDR) else {
        return false;
    };
    let Some(set_mat_addr) = (vt as usize)
        .checked_add(0x170)
        .and_then(veh_read::<u64>)
        .filter(|&a| (a as usize) >= USER_MIN_ADDR)
    else {
        return false;
    };
    // SAFETY: verified 5-arg virtual `CEntity::SetMatrix(ent, *const Mat34V, 1, 1, warp)`
    // invoked strictly on the main simulation thread (`_gt: &GameThread`).
    let f: extern "system" fn(u64, *const Mat34V, u8, u8, u8) =
        unsafe { core::mem::transmute(set_mat_addr as usize) };
    f(ent, mat, 1, 1, u8::from(warp));
    true
}

/// Moves an entity cleanly without a portal rescan or ped task reset via
/// virtual `CEntity::SetPosition(ent, &Vec4A, bUpdatePhys=1, bUpdateWorld=1, bWarp=0)`.
///
/// Must only be called on the game thread (`&GameThread`).
pub fn set_position_light(
    _gt: &GameThread,
    slab: Option<&PoolSlab>,
    ent: u64,
    pos: [f32; 3],
) -> bool {
    let ent_u = ent as usize;
    if ent_u < USER_MIN_ADDR || !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
        return false;
    }
    let vtable = match slab {
        Some(s) => s.read_field_in_entity::<u64>(ent_u, 0),
        None => veh_read::<u64>(ent_u),
    };
    let Some(vt) = vtable.filter(|&v| (v as usize) >= USER_MIN_ADDR) else {
        return false;
    };
    let Some(set_pos_addr) = (vt as usize)
        .checked_add(0x178)
        .and_then(veh_read::<u64>)
        .filter(|&a| (a as usize) >= USER_MIN_ADDR)
    else {
        return false;
    };
    let world_pos = Vec4A([pos[0], pos[1], pos[2], 0.0]);
    // SAFETY: verified 5-arg virtual `CEntity::SetPosition(ent, *const Vec4A, 1, 1, 0)`
    // invoked strictly on the main simulation thread (`_gt: &GameThread`).
    let f: extern "system" fn(u64, *const Vec4A, u8, u8, u8) =
        unsafe { core::mem::transmute(set_pos_addr as usize) };
    f(ent, &world_pos, 1, 1, 0);
    true
}

/// Teleports any `CEntity*` (`CPed*`, `CVehicle*`, `CObject*`) cleanly via the
/// engine's own `CPed::TeleportInner` (for peds) or virtual
/// `CEntity::SetMatrix` + physics-sync commit, using zero-syscall Tier 1/2
/// reads for all entity metadata.
///
/// - When `basis_override` is `Some((right, forward))`, derives an orthonormal
///   `up = normalize(right × forward)`.
/// - Only passes `bWarp = 1` on far moves (`> 12 m`) so per-tick corrections
///   never overflow the engine's 64-slot `CPortalTracker` ring buffer.
/// - Must only be called on the game thread (`&GameThread`).
pub fn teleport_entity(
    gt: &GameThread,
    slab: Option<&PoolSlab>,
    base: u64,
    rvas: &RvaTable,
    ent: u64,
    pos: [f32; 3],
    basis_override: Option<([f32; 3], [f32; 3])>,
    reset_vel: bool,
) -> bool {
    let ent_u = ent as usize;
    if ent_u < USER_MIN_ADDR || !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
        return false;
    }
    let orig = match slab {
        Some(s) => read_matrix_in_slab(s, ent_u, rvas),
        None => read_matrix_veh(ent_u, rvas),
    };
    let Some(orig) = orig else {
        return false;
    };

    let dx = pos[0] - orig.pos[0];
    let dy = pos[1] - orig.pos[1];
    let dz = pos[2] - orig.pos[2];
    let is_far_warp = (dx * dx + dy * dy + dz * dz) > 144.0;

    let (r, f, u) = if let Some((br, bf)) = basis_override {
        let cu = [
            br[1] * bf[2] - br[2] * bf[1],
            br[2] * bf[0] - br[0] * bf[2],
            br[0] * bf[1] - br[1] * bf[0],
        ];
        let ulen = (cu[0] * cu[0] + cu[1] * cu[1] + cu[2] * cu[2]).sqrt();
        if ulen > 0.001 {
            (br, bf, [cu[0] / ulen, cu[1] / ulen, cu[2] / ulen])
        } else {
            (br, bf, orig.up)
        }
    } else {
        (orig.right, orig.forward, orig.up)
    };

    let mat = Mat34V {
        right: [r[0], r[1], r[2], 0.0],
        forward: [f[0], f[1], f[2], 0.0],
        up: [u[0], u[1], u[2], 0.0],
        pos_packed: pack_sector_pos(pos),
    };

    let ent_type = match slab {
        Some(s) => s.read_field_in_entity::<u8>(ent_u, rvas.entity_type as usize),
        None => ent_u
            .checked_add(rvas.entity_type as usize)
            .and_then(veh_read::<u8>),
    }
    .unwrap_or(0);

    let mut called_vtable = false;
    let mut used_ped_teleport = false;

    if ent_type == 3 && base != 0 && rvas.fn_ped_teleport != 0 {
        let world_pos = Vec4A([pos[0], pos[1], pos[2], 0.0]);
        let (heading_rad, set_heading) = if let Some((_, fwd_ov)) = basis_override {
            (heading_rad_from_forward(fwd_ov), 1u8)
        } else {
            (0.0f32, 0u8)
        };
        // SAFETY: verified 7-arg `CPed::TeleportInner(CPed*, &Vec4A, f32, u8, u8, u8, u8)`
        // invoked strictly on the main simulation thread (`gt: &GameThread`).
        let ped_tp: extern "system" fn(u64, *const Vec4A, f32, u8, u8, u8, u8) =
            unsafe { core::mem::transmute((base + rvas.fn_ped_teleport) as usize) };
        ped_tp(ent, &world_pos, heading_rad, set_heading, 1, 1, 1);
        called_vtable = true;
        used_ped_teleport = true;
    } else {
        let vtable = match slab {
            Some(s) => s.read_field_in_entity::<u64>(ent_u, 0),
            None => veh_read::<u64>(ent_u),
        };
        if let Some(vt) = vtable.filter(|&v| (v as usize) >= USER_MIN_ADDR) {
            if ent_type == 3 {
                if basis_override.is_some()
                    && let Some(set_mat_addr) = (vt as usize)
                        .checked_add(0x170)
                        .and_then(veh_read::<u64>)
                        .filter(|&a| (a as usize) >= USER_MIN_ADDR)
                {
                    let set_mat_fn: extern "system" fn(u64, *const Mat34V, u8, u8, u8) =
                        unsafe { core::mem::transmute(set_mat_addr as usize) };
                    set_mat_fn(ent, &mat, 1, 1, 1);
                }
                if let Some(set_pos_addr) = (vt as usize)
                    .checked_add(0x178)
                    .and_then(veh_read::<u64>)
                    .filter(|&a| (a as usize) >= USER_MIN_ADDR)
                {
                    let world_pos = Vec4A([pos[0], pos[1], pos[2], 0.0]);
                    let set_pos_fn: extern "system" fn(u64, *const Vec4A, u8, u8, u8) =
                        unsafe { core::mem::transmute(set_pos_addr as usize) };
                    set_pos_fn(ent, &world_pos, 1, 1, 1);
                    called_vtable = true;
                }
            } else if let Some(set_mat_addr) = (vt as usize)
                .checked_add(0x170)
                .and_then(veh_read::<u64>)
                .filter(|&a| (a as usize) >= USER_MIN_ADDR)
            {
                let set_mat_fn: extern "system" fn(u64, *const Mat34V, u8, u8, u8) =
                    unsafe { core::mem::transmute(set_mat_addr as usize) };
                set_mat_fn(ent, &mat, 1, 1, u8::from(is_far_warp));
                called_vtable = true;
            }
        }
    }

    if !called_vtable {
        match slab {
            Some(s) => {
                let _ = s.write_field_in_entity::<[u32; 4]>(
                    ent_u,
                    rvas.ped_pos_packed as usize,
                    mat.pos_packed,
                );
            }
            None => {
                if let Some(addr) = ent_u.checked_add(rvas.ped_pos_packed as usize) {
                    let _ = veh_write::<[u32; 4]>(addr, mat.pos_packed);
                }
            }
        }
    }

    // Sync physics capsule/collider for CVehicle (2), CPed fallback (3), CObject (4).
    if !used_ped_teleport
        && (2..=4).contains(&ent_type)
        && base != 0
        && rvas.fn_get_phys_sync_comp != 0
        && rvas.fn_commit_phys_sync != 0
    {
        let ent_id = match slab {
            Some(s) => s.read_field_in_entity::<u32>(ent_u, rvas.ped_entity_id as usize),
            None => ent_u
                .checked_add(rvas.ped_entity_id as usize)
                .and_then(veh_read::<u32>),
        };
        if let Some(ent_id) = ent_id {
            let get_sync: extern "system" fn(u32) -> u64 =
                unsafe { core::mem::transmute((base + rvas.fn_get_phys_sync_comp) as usize) };
            let sync_comp = get_sync(ent_id);
            if (sync_comp as usize) >= USER_MIN_ADDR {
                let commit: extern "system" fn(u64) =
                    unsafe { core::mem::transmute((base + rvas.fn_commit_phys_sync) as usize) };
                commit(sync_comp);
            }
        }
    }

    if reset_vel && !used_ped_teleport {
        let _ = set_velocity(gt, slab, base, rvas, ent, None, [0.0, 0.0, 0.0]);
    }

    called_vtable
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::VehGuard;
    use core::mem::{align_of, size_of};
    use core::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn abi_struct_layouts() {
        assert_eq!(size_of::<Vec4A>(), 16);
        assert_eq!(align_of::<Vec4A>(), 16);
        assert_eq!(size_of::<Mat34V>(), 64);
        assert_eq!(align_of::<Mat34V>(), 16);
        assert_eq!(size_of::<ScriptHandle>(), 16);
        assert_eq!(align_of::<ScriptHandle>(), 16);
    }

    #[test]
    fn sector_pos_round_trip() {
        for world in [
            [0.0, 0.0, 0.0],
            [1420.25, -1840.75, 12.5],
            [-32.0, -64.5, -10.25],
            [31.999, 32.0, 500.0],
        ] {
            let packed = pack_sector_pos(world);
            let unpacked = unpack_sector_pos(packed);
            for i in 0..3 {
                assert!(
                    (unpacked[i] - world[i]).abs() < 1e-3,
                    "axis {i}: got {}, expected {}",
                    unpacked[i],
                    world[i]
                );
            }
        }
    }

    #[test]
    fn heading_conventions() {
        // North (+Y): 0 deg in both RAGE and compass.
        assert!((heading_deg_from_forward([0.0, 1.0, 0.0]) - 0.0).abs() < 1e-4);
        assert!((compass_deg_from_forward([0.0, 1.0, 0.0]) - 0.0).abs() < 1e-4);
        // West (-X): 90 deg RAGE (CCW), 270 deg compass (CW).
        assert!((heading_deg_from_forward([-1.0, 0.0, 0.0]) - 90.0).abs() < 1e-4);
        assert!((compass_deg_from_forward([-1.0, 0.0, 0.0]) - 270.0).abs() < 1e-4);
        // South (-Y): 180 deg in both.
        assert!((heading_deg_from_forward([0.0, -1.0, 0.0]) - 180.0).abs() < 1e-4);
        assert!((compass_deg_from_forward([0.0, -1.0, 0.0]) - 180.0).abs() < 1e-4);
        // East (+X): 270 deg RAGE (CCW), 90 deg compass (CW).
        assert!((heading_deg_from_forward([1.0, 0.0, 0.0]) - 270.0).abs() < 1e-4);
        assert!((compass_deg_from_forward([1.0, 0.0, 0.0]) - 90.0).abs() < 1e-4);
    }

    #[test]
    fn script_handle_validity() {
        assert!(!ScriptHandle([0, 0]).is_valid());
        assert!(!ScriptHandle([0xFFFF_FFFF, 1]).is_valid());
        assert!(!ScriptHandle([1, 0xFFFF_FFFF_0000_0000]).is_valid());
        assert!(ScriptHandle([0x1234_5678, 0x9ABC_DEF0]).is_valid());
    }

    #[test]
    fn slab_matrix_pos_and_heading_reads() {
        let mut storage = vec![0u8; 4 * 256];
        let mut flags = vec![0x8000_0000u32; 4];
        let slab = PoolSlab::from_raw(
            storage.as_ptr() as usize,
            storage.as_mut_ptr() as usize,
            256,
            4,
            flags.as_mut_ptr() as usize,
            0x8000_0000,
        )
        .unwrap();

        let ent = slab.entity_ptr(1).unwrap();
        let expected = EntityTransform {
            right: [0.0, 1.0, 0.0],
            forward: [-1.0, 0.0, 0.0],
            up: [0.0, 0.0, 1.0],
            pos: [512.5, -256.25, 18.0],
        };
        let mat = expected.to_mat34v();
        assert!(slab.write_field_in_entity::<Mat34V>(ent, 0x40, mat));

        let rvas = RvaTable::default();
        let got = read_matrix_in_slab(&slab, ent, &rvas).expect("read matrix");
        assert_eq!(got.right, expected.right);
        assert_eq!(got.forward, expected.forward);
        assert_eq!(got.up, expected.up);
        assert!((got.pos[0] - expected.pos[0]).abs() < 1e-3);
        assert!((got.pos[1] - expected.pos[1]).abs() < 1e-3);
        assert!((got.pos[2] - expected.pos[2]).abs() < 1e-3);

        let pos = read_position_in_slab(&slab, ent, &rvas).expect("read pos");
        assert!((pos[0] - 512.5).abs() < 1e-3);

        let hdeg = read_heading_deg_in_slab(&slab, ent, &rvas).expect("read heading");
        assert!((hdeg - 90.0).abs() < 1e-3);

        // Non-finite values rejected cleanly.
        assert!(slab.write_field_in_entity::<f32>(ent, 0x50, f32::NAN));
        assert!(read_matrix_in_slab(&slab, ent, &rvas).is_none());
        assert!(read_heading_rad_in_slab(&slab, ent, &rvas).is_none());
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn virtual_set_matrix_and_set_position_light_dispatch() {
        static SET_MAT_CALLED: AtomicBool = AtomicBool::new(false);
        static SET_POS_CALLED: AtomicBool = AtomicBool::new(false);

        extern "system" fn mock_set_matrix(
            _ent: u64,
            mat: *const Mat34V,
            upd_phys: u8,
            upd_world: u8,
            warp: u8,
        ) {
            let m = unsafe { *mat };
            let p = unpack_sector_pos(m.pos_packed);
            assert_eq!(upd_phys, 1);
            assert_eq!(upd_world, 1);
            assert_eq!(warp, 1);
            assert!((p[0] - 42.0).abs() < 1e-3);
            SET_MAT_CALLED.store(true, Ordering::SeqCst);
        }

        extern "system" fn mock_set_pos(
            _ent: u64,
            pos: *const Vec4A,
            upd_phys: u8,
            upd_world: u8,
            warp: u8,
        ) {
            let v = unsafe { *pos };
            assert_eq!(upd_phys, 1);
            assert_eq!(upd_world, 1);
            assert_eq!(warp, 0);
            assert!((v.0[1] - 99.0).abs() < 1e-3);
            SET_POS_CALLED.store(true, Ordering::SeqCst);
        }

        let _veh = VehGuard::install().expect("install VEH");
        let mut vtable = [0u64; 0x200 / 8];
        vtable[0x170 / 8] = mock_set_matrix as *const () as usize as u64;
        vtable[0x178 / 8] = mock_set_pos as *const () as usize as u64;

        let mut storage = vec![0u8; 2 * 256];
        let mut flags = vec![0x8000_0000u32; 2];
        let slab = PoolSlab::from_raw(
            storage.as_ptr() as usize,
            storage.as_mut_ptr() as usize,
            256,
            2,
            flags.as_mut_ptr() as usize,
            0x8000_0000,
        )
        .unwrap();
        let ent = slab.entity_ptr(0).unwrap();
        assert!(slab.write_field_in_entity::<u64>(ent, 0, vtable.as_ptr() as u64));

        // SAFETY: unit test owns the mock vtable; no RAGE TLS touched.
        let gt = unsafe { GameThread::assert_current_thread() };
        let mat = EntityTransform {
            right: [1.0, 0.0, 0.0],
            forward: [0.0, 1.0, 0.0],
            up: [0.0, 0.0, 1.0],
            pos: [42.0, 10.0, 5.0],
        }
        .to_mat34v();

        SET_MAT_CALLED.store(false, Ordering::SeqCst);
        SET_POS_CALLED.store(false, Ordering::SeqCst);
        assert!(set_matrix(&gt, Some(&slab), ent as u64, &mat, true));
        assert!(SET_MAT_CALLED.load(Ordering::SeqCst));

        assert!(set_position_light(&gt, Some(&slab), ent as u64, [1.0, 99.0, 3.0]));
        assert!(SET_POS_CALLED.load(Ordering::SeqCst));
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn native_handle_velocity_and_teleport_dispatch() {
        use core::sync::atomic::AtomicU32;

        static HANDLE_CALLS: AtomicU32 = AtomicU32::new(0);
        static VEL_SET_CALLS: AtomicU32 = AtomicU32::new(0);
        static SYNC_COMMITS: AtomicU32 = AtomicU32::new(0);
        static TP_SET_MAT_WARP: AtomicU32 = AtomicU32::new(99);

        extern "system" fn mock_get_handle(ent: u64, out: *mut ScriptHandle, mode: u32) {
            assert_eq!(mode, 2);
            unsafe {
                *out = ScriptHandle([ent, 0x0001_0002_0003_0004]);
            }
            HANDLE_CALLS.fetch_add(1, Ordering::SeqCst);
        }

        extern "system" fn mock_get_vel(out: *mut Vec4A, handle: *const ScriptHandle, flag: u8) {
            assert_eq!(flag, 0);
            assert!(unsafe { (*handle).is_valid() });
            unsafe {
                *out = Vec4A([12.5, -3.25, 0.5, 0.0]);
            }
        }

        extern "system" fn mock_set_vel(handle: *const ScriptHandle, vel: *const Vec4A) {
            assert!(unsafe { (*handle).is_valid() });
            let v = unsafe { *vel };
            assert!(v.0[0].is_finite());
            VEL_SET_CALLS.fetch_add(1, Ordering::SeqCst);
        }

        extern "system" fn mock_get_sync(ent_id: u32) -> u64 {
            assert_eq!(ent_id, 555);
            0x0002_0000 // dummy non-null address >= USER_MIN_ADDR
        }

        extern "system" fn mock_commit_sync(sync_comp: u64) {
            assert_eq!(sync_comp, 0x0002_0000);
            SYNC_COMMITS.fetch_add(1, Ordering::SeqCst);
        }

        extern "system" fn mock_tp_set_mat(
            _ent: u64,
            mat: *const Mat34V,
            upd_phys: u8,
            upd_world: u8,
            warp: u8,
        ) {
            assert_eq!(upd_phys, 1);
            assert_eq!(upd_world, 1);
            let p = unpack_sector_pos(unsafe { (*mat).pos_packed });
            assert!((p[0] - 250.0).abs() < 1e-3);
            TP_SET_MAT_WARP.store(u32::from(warp), Ordering::SeqCst);
        }

        let _veh = VehGuard::install().expect("install VEH");

        let addrs = [
            mock_get_handle as *const () as usize as u64,
            mock_get_vel as *const () as usize as u64,
            mock_set_vel as *const () as usize as u64,
            mock_get_sync as *const () as usize as u64,
            mock_commit_sync as *const () as usize as u64,
        ];
        let base = addrs.iter().copied().min().unwrap() - 0x1000;

        let mut rvas = RvaTable::default();
        rvas.fn_get_script_handle_for_entity = addrs[0] - base;
        rvas.fn_get_entity_speed_vector = addrs[1] - base;
        rvas.fn_set_entity_velocity_h = addrs[2] - base;
        rvas.fn_get_phys_sync_comp = addrs[3] - base;
        rvas.fn_commit_phys_sync = addrs[4] - base;

        let mut vtable = [0u64; 0x200 / 8];
        vtable[0x170 / 8] = mock_tp_set_mat as *const () as usize as u64;

        let mut storage = vec![0u8; 2 * 256];
        let mut flags = vec![0x8000_0000u32; 2];
        let slab = PoolSlab::from_raw(
            storage.as_ptr() as usize,
            storage.as_mut_ptr() as usize,
            256,
            2,
            flags.as_mut_ptr() as usize,
            0x8000_0000,
        )
        .unwrap();
        let ent = slab.entity_ptr(0).unwrap();
        assert!(slab.write_field_in_entity::<u64>(ent, 0, vtable.as_ptr() as u64));
        assert!(slab.write_field_in_entity::<u8>(ent, rvas.entity_type as usize, 2)); // CVehicle
        assert!(slab.write_field_in_entity::<u32>(ent, rvas.ped_entity_id as usize, 555));
        let start_mat = EntityTransform {
            right: [1.0, 0.0, 0.0],
            forward: [0.0, 1.0, 0.0],
            up: [0.0, 0.0, 1.0],
            pos: [0.0, 0.0, 5.0],
        }
        .to_mat34v();
        assert!(slab.write_field_in_entity::<Mat34V>(ent, 0x40, start_mat));

        let gt = unsafe { GameThread::assert_current_thread() };

        HANDLE_CALLS.store(0, Ordering::SeqCst);
        VEL_SET_CALLS.store(0, Ordering::SeqCst);
        SYNC_COMMITS.store(0, Ordering::SeqCst);
        TP_SET_MAT_WARP.store(99, Ordering::SeqCst);

        let h = get_script_handle(&gt, base, &rvas, ent as u64).expect("script handle");
        assert!(h.is_valid());
        assert_eq!(HANDLE_CALLS.load(Ordering::SeqCst), 1);

        let vel = read_velocity_with_handle(&gt, base, &rvas, h).expect("vel");
        assert_eq!(vel, [12.5, -3.25, 0.5]);
        assert_eq!(HANDLE_CALLS.load(Ordering::SeqCst), 1, "cached handle skipped lookup");

        let vel2 = read_velocity(&gt, base, &rvas, ent as u64).expect("vel2");
        assert_eq!(vel2, [12.5, -3.25, 0.5]);

        assert!(set_velocity(&gt, Some(&slab), base, &rvas, ent as u64, Some(h), [1.0, 2.0, 3.0]));
        assert_eq!(VEL_SET_CALLS.load(Ordering::SeqCst), 1);

        // Teleport > 12 m with reset_vel=true -> warp=1, physics sync committed, velocity reset.
        let ok = teleport_entity(
            &gt,
            Some(&slab),
            base,
            &rvas,
            ent as u64,
            [250.0, 0.0, 5.0],
            Some(([0.0, 1.0, 0.0], [-1.0, 0.0, 0.0])),
            true,
        );
        assert!(ok);
        assert_eq!(TP_SET_MAT_WARP.load(Ordering::SeqCst), 1);
        assert_eq!(SYNC_COMMITS.load(Ordering::SeqCst), 1);
        assert_eq!(VEL_SET_CALLS.load(Ordering::SeqCst), 2);
    }
}
