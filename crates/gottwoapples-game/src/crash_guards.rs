// SPDX-License-Identifier: GPL-3.0-or-later
// Portions ported from sixm (https://github.com/traidy2222/sixm, mods/sixm/src/native_guards.rs, mods/sixm/src/crashfix.rs, mods/sixm/src/code_patch.rs @ 1be8424), GPL-3.0-or-later, sixm contributors.
//! Crash-site guards, delete ledger, and title binary guards for GTA VI Xbox Series `1.0.2.1`
//! (`game_scarlett_master.exe`).
//!
//! Combines three layers of protection before spawning and retiring hundreds of ambient copies:
//! 1. **Known crash-site catalog & invariants**:
//!    - `GET_PED_NEARBY_PEDS` (`0x0558_F1EA`): forbidden (corrupts script array memory).
//!    - `CREATE_PED` with `ID_BOX = 0` (`0x0558_F29B`): rejected via [`validate_create_ped_id_box`].
//!    - Double delete (`0x024A_5EEE`): prevented via [`DeleteLedger`] (10 s retry cooldown) on top
//!      of `veh_delete_record` / `ped_delete_record` checks.
//!    - Unsettled ped task fault (`0x013B_42CF`): prevented via [`crate::ped::can_take_task`].
//! 2. **Position-independent title code guards** (all 21 sites **high-confidence verified**
//!    byte-for-byte against `game_scarlett_master.exe` `1.0.2.1`, and verified disjoint from every
//!    `gottwoapples-hookhub` callsite: `MainTick`, `PauseSafeTick`, `CamUpdate`, `skin_mtx_*`):
//!    - Installed safely while peer threads are suspended and checked not to have `RIP` inside the
//!      patched range (`replace_code`), only over exact expected bytes, and idempotent across
//!      reloads (`FF 25` check).
//! 3. **Default-off**: [`install_title_crash_guards`] is only invoked when `[world] mode = shared`
//!    so `[world] mode = empty` leaves title code untouched.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::mem::USER_MIN_ADDR;

// ---------------------------------------------------------------------------
// Known crash-site fault RVAs & runtime invariants
// ---------------------------------------------------------------------------

/// Known crash RVA: `GET_PED_NEARBY_PEDS` corrupts script memory in its sweep. **Never call it.**
pub const FORBIDDEN_GET_PED_NEARBY_PEDS_FAULT_RVA: u64 = 0x0558_F1EA;

/// Known crash RVA: double-delete of a ped whose delete record was already queued/torn down
/// (`ped_remove_step1` writing `+0x14` bit 0 without checking record existence).
pub const DOUBLE_DELETE_FAULT_RVA: u64 = 0x024A_5EEE;

/// Known crash RVA: `CREATE_PED` / `_CREATE_PED_OUTFIT` invoked with `ID_BOX = 0`.
pub const CREATE_PED_ID_BOX_ZERO_FAULT_RVA: u64 = 0x0558_F29B;

/// Known crash RVA: issuing a task to an unsettled ped (`dead / ragdoll / falling / getting up`).
pub const UNSETTLED_TASK_FAULT_RVA: u64 = 0x013B_42CF;

/// Minimum wait before retrying destruction on the same `(entity_ptr, slot_flags)` pair
/// (prevents `0x024A_5EEE` double-delete crashes while the engine drains its teardown ring).
pub const DELETE_RETRY_COOLDOWN: Duration = Duration::from_secs(10);

/// Default safe non-zero `ID_BOX` script resource ID for `CREATE_PED` when native creation is used.
pub const SAFE_CREATE_PED_ID_BOX: u32 = 0x8000_0004;

/// Rejects `id_box == 0` so `CREATE_PED` can never hit the `0x0558_F29B` null-resource fault.
#[inline]
pub const fn validate_create_ped_id_box(id_box: u32) -> bool {
    id_box != 0
}

// ---------------------------------------------------------------------------
// Delete Ledger (10 s double-delete guard against `0x024A_5EEE`)
// ---------------------------------------------------------------------------

/// Tracks recently submitted `(entity_ptr, slot_flags)` destructions and refuses any retry within
/// [`DELETE_RETRY_COOLDOWN`] (10 s).
///
/// Keying on `(entity_ptr, slot_flags)` incorporates the pool's 10-bit generation counter so a
/// newly spawned entity that reuses the same pool slot address gets a distinct key immediately.
#[derive(Clone, Debug)]
pub struct DeleteLedger {
    cooldown: Duration,
    submitted: HashMap<(u64, u32), Instant>,
    ops: u32,
}

impl Default for DeleteLedger {
    fn default() -> Self {
        Self::new(DELETE_RETRY_COOLDOWN)
    }
}

impl DeleteLedger {
    pub fn new(cooldown: Duration) -> Self {
        Self {
            cooldown,
            submitted: HashMap::new(),
            ops: 0,
        }
    }

    /// Returns `true` if `key` has not been submitted for deletion within the cooldown window.
    #[inline]
    pub fn can_delete(&self, key: (u64, u32), now: Instant) -> bool {
        self.submitted
            .get(&key)
            .is_none_or(|&at| now.saturating_duration_since(at) >= self.cooldown)
    }

    /// Records that `key` was just queued for deletion at `now`.
    pub fn record_deleted(&mut self, key: (u64, u32), now: Instant) {
        self.submitted.insert(key, now);
        self.ops = self.ops.wrapping_add(1);
        if self.ops.is_multiple_of(128) || self.submitted.len() > 2048 {
            self.prune(now);
        }
    }

    /// Removes entries older than the cooldown window.
    pub fn prune(&mut self, now: Instant) {
        let cd = self.cooldown;
        self.submitted
            .retain(|_, &mut at| now.saturating_duration_since(at) < cd);
    }

    pub fn clear(&mut self) {
        self.submitted.clear();
        self.ops = 0;
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.submitted.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.submitted.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Verified 1.0.2.1 title crash-site guard constants & x64 stub builders
// (All RVAs and byte patterns verified 100% against `game_scarlett_master.exe`)
// ---------------------------------------------------------------------------

pub mod sites {
    // Vehicle-part contact surface null deref (`title+0x26EA7A` via `0x2C7B4C`).
    pub const CONTACT_AT: usize = 0x002C_7B4C;
    pub const CONTACT_ARGS_AT: usize = 0x002C_7B38;
    pub const CONTACT_ARGS: [u8; 20] = [
        0x48, 0x8B, 0x14, 0x08, 0x8B, 0x4C, 0x24, 0x30, 0x89, 0x4C, 0x24, 0x20, 0x48, 0x8D, 0x8C,
        0x24, 0xC0, 0, 0, 0,
    ];
    pub const CONTACT_ZERO_AT: usize = 0x002C_75AE;
    pub const CONTACT_ZERO: [u8; 4] = [0xC5, 0xC8, 0x57, 0xF6];
    pub const CONTACT_BYTES: [u8; 14] = [
        0xE8, 0xFF, 0x6C, 0xFA, 0xFF, 0xC5, 0xF8, 0x28, 0x84, 0x24, 0xC0, 0, 0, 0,
    ];
    pub const CONTACT_EMPTY: usize = 0x002C_7808;
    pub const CONTACT_EMPTY_BYTES: [u8; 18] = [
        0xC4, 0xC1, 0x78, 0x29, 0xB4, 0x3E, 0x50, 0x24, 0, 0, 0x4D, 0x8D, 0x8C, 0x3E, 0x10, 0x1C,
        0, 0,
    ];
    pub const CONTACT_SAMPLER: usize = 0x0026_E850;

    // State machine linked object read of 0 at `title+0x812893`.
    pub const LINK_AT: usize = 0x0081_2884;
    pub const LINK_BYTES: [u8; 24] = [
        0x48, 0x8B, 0x8E, 0x80, 7, 0, 0, 0x48, 0x8D, 0x7C, 0x24, 0x20, 0x48, 0x89, 0xFA, 0x48,
        0x8B, 0x01, 0xFF, 0x90, 0xB0, 0, 0, 0,
    ];
    pub const LINK_GONE: usize = 0x0081_299C;
    pub const LINK_GONE_BYTES: [u8; 26] = [
        0x80, 0xA6, 4, 8, 0, 0, 0xDF, 0x48, 0x89, 0xF1, 0x66, 0xBA, 4, 0, 0xE8, 0xB1, 0x0C, 0, 0,
        0x31, 0xFF, 0xE9, 0x52, 0xFF, 0xFF, 0xFF,
    ];

    // World-unload object destroy `int3` at `title+0x810BC2`.
    pub const DESTROY_AT: usize = 0x0081_0BB0;
    pub const DESTROY_BYTES: [u8; 19] = [
        0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x89, 0xCE, 0xE8, 0x22, 0x5A, 0x75, 0x04, 0x84,
        0xC0, 0x75, 0x01, 0xCC,
    ];
    pub const REGISTERED: usize = 0x04F6_65E0;

    // Ground check null contact list (`title+0x33ADB05` via `0x33AE923`).
    pub const GROUND_AT: usize = 0x033A_E923;
    pub const GROUND_BYTES: [u8; 21] = [
        0x0F, 0xB7, 0x5E, 0x1E, 0x66, 0x85, 0xDB, 0x0F, 0x84, 0xA3, 0, 0, 0, 0x80, 0xBC, 0x24,
        0xD8, 0, 0, 0, 0,
    ];
    pub const GROUND_NONE: usize = 0x033A_E9D3;
    pub const GROUND_NONE_BYTES: [u8; 6] = [0x66, 0x85, 0xDB, 0x0F, 0x95, 0xC0];

    // Per-frame list walk null entry+0x10 (`title+0x1EC8C3D`).
    pub const LIST_WALK_AT: usize = 0x01EC_8C2F;
    pub const LIST_WALK_EXPECT: [u8; 20] = [
        0x48, 0x8B, 0x47, 0x10, 0x49, 0xBC, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0x80, 0x78, 0x28,
        0x00, 0x0F, 0x88,
    ];
    pub const LIST_WALK_LEN: usize = 24;
    pub const LIST_WALK_FINISHED: usize = 0x01EC_8C47;
    pub const LIST_WALK_NEXT: usize = 0x01EC_8D53;

    // `GET_CLOSEST_VEHICLE` seat filter fault (`0x4AAD563`).
    pub const SEAT_FILTER_AT: usize = 0x04AA_D563;
    pub const SEAT_FILTER_EXPECT: [u8; 17] = [
        0x49, 0x8B, 0x4E, 0x08, 0xE8, 0x14, 0x8D, 0x30, 0x00, 0x39, 0xC3, 0x0F, 0x83, 0x8A, 0x00,
        0x00, 0x00,
    ];
    pub const SEAT_FILTER_DONE: usize = 0x04AA_D5FE;

    // Per-part update null `+0x1180` derefs (`0x506E0A0`, `0x5CAE950`).
    pub const PART_UPDATE_AT: usize = 0x0506_E0A0;
    pub const PART_UPDATE_EXPECT: [u8; 18] = [
        0x56, 0x57, 0x48, 0x83, 0xEC, 0x78, 0xC5, 0xF8, 0x29, 0x7C, 0x24, 0x60, 0xC5, 0xF8, 0x29,
        0x74, 0x24, 0x50,
    ];
    pub const PART_PLACE_AT: usize = 0x05CA_E950;
    pub const PART_PLACE_EXPECT: [u8; 15] = [
        0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xD8, 0x00, 0x00, 0x00,
    ];

    // Empty getter null `rcx` / `[rcx+0x68]` (`0x4E3FA80`, commonest ped-copy fault).
    pub const EMPTY_GETTER_AT: usize = 0x04E3_FA80;
    pub const EMPTY_GETTER_EXPECT: [u8; 16] = [
        0x48, 0x8B, 0x41, 0x68, 0xC5, 0xFA, 0x10, 0x40, 0x40, 0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        0xCC,
    ];

    // Vehicle update / physics / collision / state-machine allocation guards.
    pub const VEH_LOOKUP_FN: usize = 0x04DA_0DF0;
    pub const VEHICLE_AT: usize = 0x035F_43BA;
    pub const VEHICLE_FAIL: usize = 0x035F_650E;
    pub const VEHICLE_BYTES: [u8; 16] = [
        0xF6, 0x40, 0x28, 4, 0x0F, 0x84, 0x4A, 0x21, 0, 0, 0x8A, 0x46, 0x31, 0x8A, 0x4E, 0x36,
    ];
    pub const COLLISION_AT: usize = 0x0505_AC22;
    pub const COLLISION_COMMON: usize = 0x0505_AC46;
    pub const COLLISION_BYTES: [u8; 19] = [
        0x8B, 0xAB, 0x9C, 0, 0, 0, 0x89, 0xE9, 0xE8, 0xC1, 0x61, 0xD4, 0xFF, 0xF6, 0x40, 0x28, 6,
        0x75, 0x11,
    ];
    pub const PARTS_AT: usize = 0x0518_D3C0;
    pub const PARTS_BYTES: [u8; 19] = [
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC,
        0x98, 2, 0, 0,
    ];
    pub const STEER_AT: usize = 0x0513_64AE;
    pub const STEER_BYTES: [u8; 14] = [
        0x4C, 0x8B, 0x81, 0x80, 0x11, 0, 0, 0x48, 0x8B, 0x91, 0x68, 0x11, 0, 0,
    ];
    pub const STEER_ENTRY_AT: usize = 0x0513_6380;
    pub const STEER_ENTRY: [u8; 35] = [
        0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x60, 0xC5, 0x78, 0x29, 0x4C,
        0x24, 0x50, 0xC5, 0x78, 0x29, 0x44, 0x24, 0x40, 0xC5, 0xF8, 0x29, 0x7C, 0x24, 0x30, 0xC5,
        0xF8, 0x29, 0x74, 0x24, 0x20,
    ];
    pub const STEER_EXIT_AT: usize = 0x0513_66C5;
    pub const STEER_EXIT: [u8; 36] = [
        0xC5, 0xF8, 0x28, 0x74, 0x24, 0x20, 0xC5, 0xF8, 0x28, 0x7C, 0x24, 0x30, 0xC5, 0x78, 0x28,
        0x44, 0x24, 0x40, 0xC5, 0x78, 0x28, 0x4C, 0x24, 0x50, 0x48, 0x83, 0xC4, 0x60, 0x5B, 0x5F,
        0x5E, 0x41, 0x5E, 0x41, 0x5F, 0xC3,
    ];
    pub const MOTION_ENTRY_AT: usize = 0x03CF_ED30;
    pub const MOTION_ENTRY_BYTES: [u8; 19] = [
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC,
        0x28, 8, 0, 0,
    ];
    pub const MOTION_AT: usize = 0x03D0_3745;
    pub const MOTION_FAIL: usize = 0x03D0_3966;
    pub const MOTION_BYTES: [u8; 17] = [
        0x89, 0xD9, 0xE8, 0xA4, 0xD6, 9, 1, 0xF6, 0x40, 0x28, 4, 0x0F, 0x85, 0x10, 2, 0, 0,
    ];
    pub const BOUNDARY_AT: usize = 0x03D0_12A9;
    pub const BOUNDARY_PROLOGUE_AT: usize = 0x03D0_1280;
    pub const BOUNDARY_PROLOGUE: [u8; 41] = [
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC,
        0x88, 0, 0, 0, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x70, 0x8B, 0xB1, 0x9C, 0, 0, 0, 0x48, 0x89,
        0xCB, 0xC5, 0xF8, 0x28, 0xF2, 0x49, 0x89, 0xD6,
    ];
    pub const BOUNDARY_BYTES: [u8; 17] = [
        0x89, 0xF1, 0xE8, 0xA0, 0xEC, 0x2C, 1, 0x89, 0xF1, 0x49, 0x89, 0xC5, 0xE8, 0x26, 0xE0,
        0x14, 1,
    ];
    pub const BOUNDARY_FIRST_FN: usize = 0x04FC_FF50;
    pub const BOUNDARY_SECOND_FN: usize = 0x04E4_F2E0;
    pub const SECOND_VEHICLE_AT: usize = 0x0388_9977;
    pub const SECOND_VEHICLE_FAIL: usize = 0x0388_9FCE;
    pub const SECOND_VEHICLE_BYTES: [u8; 18] = [
        0x89, 0xD9, 0xE8, 0x72, 0x74, 0x51, 1, 0x8B, 0x40, 0x28, 0xA8, 4, 0x0F, 0x84, 0x45, 6, 0, 0,
    ];
    pub const SETUP_AT: usize = 0x0153_7542;
    pub const SETUP_FAIL: usize = 0x0153_75A8;
    pub const SETUP_BYTES: [u8; 16] = [
        0xC5, 0xFA, 0x10, 0x8F, 0x6C, 6, 0, 0, 0xC5, 0xFA, 0x10, 0x97, 0x70, 6, 0, 0,
    ];
    pub const RECORD_AT: usize = 0x0153_7562;
    pub const RECORD_BYTES: [u8; 16] = [
        0x48, 0x8B, 0x87, 0x90, 5, 0, 0, 0x8B, 0x40, 0x20, 0x83, 0xC0, 0xFD, 0x83, 0xF8, 2,
    ];
    pub const ARRAY_AT: usize = 0x0153_73FA;
    pub const ARRAY_FAIL: usize = 0x0153_74E7;
    pub const ARRAY_BYTES: [u8; 19] = [
        0x44, 0x8B, 0x44, 0x10, 0x20, 0x41, 0x83, 0xC0, 0xFD, 0x41, 0x83, 0xF8, 2, 0x0F, 0x83,
        0xDA, 0, 0, 0,
    ];
    pub const ARRAY_SCAN_AT: usize = 0x0153_744C;
    pub const ARRAY_SCAN_BYTES: [u8; 18] = [
        0x48, 0x8B, 0x86, 0x98, 5, 0, 0, 0x01, 0xD1, 0x31, 0xD2, 0xC1, 0xE1, 3, 0x48, 0x8D, 0x0C,
        0x89,
    ];
}

// ---------------------------------------------------------------------------
// Position-independent x64 guard stub builders
// ---------------------------------------------------------------------------

/// `jmp qword ptr [rip + 0]; dq to` (14 bytes).
pub fn emit_abs_jump(to: usize) -> [u8; 14] {
    let mut bytes = [0u8; 14];
    bytes[..2].copy_from_slice(&[0xFF, 0x25]);
    bytes[6..].copy_from_slice(&(to as u64).to_le_bytes());
    bytes
}

/// Indirect `call [rip+2]; jmp +8; dq to` (16 bytes), preserving caller shadow space.
fn emit_abs_call(to: usize) -> [u8; 16] {
    let mut bytes = [0xFF, 0x15, 2, 0, 0, 0, 0xEB, 8, 0, 0, 0, 0, 0, 0, 0, 0];
    bytes[8..].copy_from_slice(&(to as u64).to_le_bytes());
    bytes
}

fn patch_rel32(code: &mut [u8], disp_off: usize, target: usize) {
    let rel = i32::try_from(target as isize - disp_off as isize - 4)
        .expect("guard branch displacement out of i32 range");
    code[disp_off..disp_off + 4].copy_from_slice(&rel.to_le_bytes());
}

fn emit_jcc_near(code: &mut Vec<u8>, cc: u8) -> usize {
    code.extend_from_slice(&[0x0F, cc, 0, 0, 0, 0]);
    code.len() - 4
}

fn finish_short_branches(
    mut code: Vec<u8>,
    branches: &[usize],
    resume: usize,
    failure: usize,
) -> Vec<u8> {
    code.extend_from_slice(&emit_abs_jump(resume));
    for &disp in branches {
        code[disp] = u8::try_from(code.len() - disp - 1).expect("short guard branch out of i8");
    }
    code.extend_from_slice(&emit_abs_jump(failure));
    code
}

pub fn stub_list_walk(finished: usize, next: usize) -> Vec<u8> {
    let mut code = vec![
        0x49, 0xBC, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, // mov r12, 0xFFFFFFFF00000000
        0x48, 0x8B, 0x47, 0x10, // mov rax, [rdi+0x10]
        0x48, 0x85, 0xC0, // test rax, rax
        0x74, 0x06, // jz finished
        0x80, 0x78, 0x28, 0x00, // cmp byte [rax+0x28], 0
        0x78, 0x0E, // js next
    ];
    code.extend_from_slice(&emit_abs_jump(finished));
    code.extend_from_slice(&emit_abs_jump(next));
    code
}

pub fn stub_empty_getter() -> [u8; 29] {
    [
        0x48, 0x85, 0xC9, // test rcx, rcx
        0x74, 0x13, // jz none
        0x48, 0x8B, 0x41, 0x68, // mov rax, [rcx+0x68]
        0x48, 0x85, 0xC0, // test rax, rax
        0x74, 0x0A, // jz none
        0xC5, 0xFA, 0x10, 0x40, 0x40, // vmovss xmm0, [rax+0x40]
        0xC3, // ret
        0x90, 0x90, 0x90, 0x90, // pad
        0xC5, 0xF8, 0x57, 0xC0, // vxorps xmm0, xmm0, xmm0
        0xC3, // ret
    ]
}

pub fn stub_guard_part(at: usize, head: &[u8]) -> Vec<u8> {
    let mut code = vec![
        0x48, 0x83, 0xB9, 0x80, 0x11, 0x00, 0x00, 0x00, // cmp qword [rcx+0x1180], 0
        0x75, 0x03, // jnz on
        0x31, 0xC0, // xor eax, eax
        0xC3, // ret
    ];
    code.extend_from_slice(head);
    code.extend_from_slice(&emit_abs_jump(at + head.len()));
    code
}

pub fn stub_contact(resume: usize, empty: usize, sampler: usize) -> Vec<u8> {
    let mut code = vec![0x48, 0x85, 0xD2]; // test rdx, rdx
    let absent = emit_jcc_near(&mut code, 0x84);
    code.extend_from_slice(&emit_abs_call(sampler));
    code.extend_from_slice(&sites::CONTACT_BYTES[5..]);
    code.extend_from_slice(&emit_abs_jump(resume));
    let fallback = code.len();
    patch_rel32(&mut code, absent, fallback);
    code.extend_from_slice(&emit_abs_jump(empty));
    code
}

pub fn stub_link(resume: usize, gone: usize) -> Vec<u8> {
    let mut code = sites::LINK_BYTES[..7].to_vec();
    code.extend_from_slice(&[0x48, 0x85, 0xC9]); // test rcx, rcx
    let absent = emit_jcc_near(&mut code, 0x84);
    code.extend_from_slice(&sites::LINK_BYTES[7..]);
    code.extend_from_slice(&emit_abs_jump(resume));
    let fallback = code.len();
    patch_rel32(&mut code, absent, fallback);
    code.extend_from_slice(&emit_abs_jump(gone));
    code
}

pub fn stub_destroy(resume: usize, registered: usize) -> Vec<u8> {
    let mut code = sites::DESTROY_BYTES[..9].to_vec();
    code.extend_from_slice(&[0x48, 0xB8]);
    code.extend_from_slice(&(registered as u64).to_le_bytes());
    code.extend_from_slice(&[0xFF, 0xD0, 0x84, 0xC0]);
    let gone = emit_jcc_near(&mut code, 0x84);
    code.extend_from_slice(&emit_abs_jump(resume));
    let out = code.len();
    patch_rel32(&mut code, gone, out);
    code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x30, 0x5B, 0x5F, 0x5E, 0xC3]);
    code
}

pub fn stub_ground(resume: usize, none: usize) -> Vec<u8> {
    let mut code = sites::GROUND_BYTES[..7].to_vec();
    let no_count = emit_jcc_near(&mut code, 0x84);
    code.extend_from_slice(&[0x48, 0x83, 0x3E, 0x00]); // cmp qword [rsi], 0
    let no_list = emit_jcc_near(&mut code, 0x84);
    code.extend_from_slice(&sites::GROUND_BYTES[13..]);
    code.extend_from_slice(&emit_abs_jump(resume));
    let out = code.len();
    patch_rel32(&mut code, no_count, out);
    patch_rel32(&mut code, no_list, out);
    code.extend_from_slice(&[0x31, 0xDB]); // xor ebx, ebx
    code.extend_from_slice(&emit_abs_jump(none));
    code
}

pub fn stub_collision(resume: usize, common: usize, lookup: usize) -> Vec<u8> {
    let mut code = sites::COLLISION_BYTES[..8].to_vec();
    code.extend_from_slice(&emit_abs_call(lookup));
    code.extend_from_slice(&[0x48, 0x85, 0xC0, 0x74, 0]);
    code.extend_from_slice(&[0xF6, 0x40, 0x28, 6, 0x75, 0]);
    finish_short_branches(code, &[28, 34], resume, common)
}

pub fn stub_parts(resume: usize) -> Vec<u8> {
    let mut code = vec![0x50, 0x41, 0x52, 0x41, 0x53, 0x48, 0x85, 0xD2];
    let mut failures = vec![emit_jcc_near(&mut code, 0x84)];
    code.extend_from_slice(&[0x8B, 0x82, 0x94, 0, 0, 0, 0x85, 0xC0]);
    let empty = emit_jcc_near(&mut code, 0x8E);
    code.extend_from_slice(&[0x4C, 0x8B, 0x92, 0x98, 0, 0, 0, 0x4D, 0x85, 0xD2]);
    failures.push(emit_jcc_near(&mut code, 0x84));
    let again = code.len();
    code.extend_from_slice(&[0x4D, 0x8B, 0x1A, 0x4D, 0x85, 0xDB]);
    failures.push(emit_jcc_near(&mut code, 0x84));
    code.extend_from_slice(&[0x49, 0x83, 0xBB, 0x68, 0x11, 0, 0, 0]);
    failures.push(emit_jcc_near(&mut code, 0x84));
    code.push(0x50);
    code.extend_from_slice(&[0x41, 0x8B, 0x83, 0x30, 9, 0, 0]);
    code.extend_from_slice(&[0x41, 0x0B, 0x83, 0x34, 9, 0, 0]);
    code.extend_from_slice(&[0x41, 0x0B, 0x83, 0x38, 9, 0, 0]);
    code.extend_from_slice(&[0x25, 0xFF, 0xFF, 0xFF, 0x7F, 0x58]);
    let displaced = emit_jcc_near(&mut code, 0x85);
    code.extend_from_slice(&[0x41, 0xF6, 0x83, 0x98, 0x11, 0, 0, 4]);
    let independent = emit_jcc_near(&mut code, 0x84);
    let physics = code.len();
    patch_rel32(&mut code, displaced, physics);
    code.extend_from_slice(&[0x49, 0x83, 0xBB, 0x80, 0x11, 0, 0, 0]);
    failures.push(emit_jcc_near(&mut code, 0x84));
    let next = code.len();
    patch_rel32(&mut code, independent, next);
    code.extend_from_slice(&[0x49, 0x83, 0xC2, 8, 0xFF, 0xC8]);
    let back = emit_jcc_near(&mut code, 0x85);
    patch_rel32(&mut code, back, again);
    let original = code.len();
    patch_rel32(&mut code, empty, original);
    code.extend_from_slice(&[0x41, 0x5B, 0x41, 0x5A, 0x58]);
    code.extend_from_slice(&sites::PARTS_BYTES);
    code.extend_from_slice(&emit_abs_jump(resume));
    let failure = code.len();
    for branch in failures {
        patch_rel32(&mut code, branch, failure);
    }
    code.extend_from_slice(&[0x41, 0x5B, 0x41, 0x5A, 0x58, 0x31, 0xC0, 0xC3]);
    code
}

pub fn stub_steer(resume: usize, unwind: usize) -> Vec<u8> {
    let mut code = sites::STEER_BYTES.to_vec();
    code.extend_from_slice(&[0x4D, 0x85, 0xC0, 0x74, 14]);
    code.extend_from_slice(&emit_abs_jump(resume));
    code.extend_from_slice(&[0x31, 0xC0]);
    code.extend_from_slice(&emit_abs_jump(unwind));
    code
}

pub fn stub_motion_entry(resume: usize, lookup: usize) -> Vec<u8> {
    let mut code = vec![
        0x50, 0x8B, 0x81, 0x9C, 0, 0, 0, 0x25, 0, 0, 0x3E, 0, 0x3D, 0, 0, 4, 0, 0x58, 0x0F, 0x85,
        0, 0, 0, 0, 0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53, 0x48, 0x81,
        0xEC, 0x80, 0, 0, 0,
    ];
    for reg in 0..6u8 {
        code.extend_from_slice(&[0xF3, 0x0F, 0x7F, 0x44 + 8 * reg, 0x24, 0x20 + 16 * reg]);
    }
    code.extend_from_slice(&[0x8B, 0x89, 0x9C, 0, 0, 0]);
    code.extend_from_slice(&emit_abs_call(lookup));
    code.extend_from_slice(&[0x48, 0x85, 0xC0]);
    for reg in 0..6u8 {
        code.extend_from_slice(&[0xF3, 0x0F, 0x6F, 0x44 + 8 * reg, 0x24, 0x20 + 16 * reg]);
    }
    code.extend_from_slice(&[
        0x48, 0x8D, 0xA4, 0x24, 0x80, 0, 0, 0, 0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58,
        0x5A, 0x59, 0x58, 0x0F, 0x84, 0, 0, 0, 0,
    ]);
    let fail_branch = code.len() - 4;
    let original = code.len();
    code[20..24].copy_from_slice(&((original - 24) as i32).to_le_bytes());
    code.extend_from_slice(&sites::MOTION_ENTRY_BYTES);
    code.extend_from_slice(&emit_abs_jump(resume));
    let failure = code.len();
    code[fail_branch..fail_branch + 4]
        .copy_from_slice(&((failure - fail_branch - 4) as i32).to_le_bytes());
    code.extend_from_slice(&[0x31, 0xC0, 0xC3]);
    code
}

pub fn stub_motion(resume: usize, failure: usize, lookup: usize) -> Vec<u8> {
    let mut code = vec![0x89, 0xD9];
    code.extend_from_slice(&emit_abs_call(lookup));
    code.extend_from_slice(&[0x48, 0x85, 0xC0, 0x74, 0]);
    code.extend_from_slice(&[0xF6, 0x40, 0x28, 4, 0x75, 0]);
    finish_short_branches(code, &[22, 28], resume, failure)
}

const BOUNDARY_EPILOGUE: [u8; 26] = [
    0xC5, 0xF8, 0x28, 0x74, 0x24, 0x70, 0x48, 0x81, 0xC4, 0x88, 0, 0, 0, 0x5B, 0x5D, 0x5F, 0x5E,
    0x41, 0x5C, 0x41, 0x5D, 0x41, 0x5E, 0x41, 0x5F, 0xC3,
];

pub fn stub_boundary(resume: usize, lookup: usize, first: usize, second: usize) -> Vec<u8> {
    let mut code = vec![
        0x89, 0xF0, 0x25, 0, 0, 0x3E, 0, 0x3D, 0, 0, 4, 0, 0x75, 0, 0x89, 0xF1,
    ];
    code.extend_from_slice(&emit_abs_call(lookup));
    code.extend_from_slice(&[0x48, 0x85, 0xC0, 0x75, 0]);
    code.extend_from_slice(&[0x31, 0xC0]);
    code.extend_from_slice(&BOUNDARY_EPILOGUE);
    let original = code.len();
    code[13] = (original - 14) as u8;
    code[36] = (original - 37) as u8;
    code.extend_from_slice(&[0x89, 0xF1]);
    code.extend_from_slice(&emit_abs_call(first));
    code.extend_from_slice(&[0x89, 0xF1, 0x49, 0x89, 0xC5]);
    code.extend_from_slice(&emit_abs_call(second));
    code.extend_from_slice(&emit_abs_jump(resume));
    code
}

pub fn stub_second_vehicle(resume: usize, failure: usize, lookup: usize) -> Vec<u8> {
    let mut code = vec![0x89, 0xD9];
    code.extend_from_slice(&emit_abs_call(lookup));
    code.extend_from_slice(&[0x48, 0x85, 0xC0, 0x74, 0]);
    code.extend_from_slice(&[0x8B, 0x40, 0x28, 0xA8, 4, 0x74, 0]);
    finish_short_branches(code, &[22, 29], resume, failure)
}

pub fn stub_vehicle(resume: usize, failure: usize) -> Vec<u8> {
    finish_short_branches(
        vec![
            0x48, 0x85, 0xC0, 0x74, 0, 0xF6, 0x40, 0x28, 4, 0x74, 0, 0x8A, 0x46, 0x31, 0x8A, 0x4E,
            0x36,
        ],
        &[4, 10],
        resume,
        failure,
    )
}

pub fn stub_setup(resume: usize, failure: usize) -> Vec<u8> {
    let mut code = vec![
        0x48, 0x83, 0xBF, 0x90, 5, 0, 0, 0, 0x74, 0, 0x48, 0x83, 0xBF, 0x98, 5, 0, 0, 0, 0x74, 0,
    ];
    code.extend_from_slice(&sites::SETUP_BYTES);
    finish_short_branches(code, &[9, 19], resume, failure)
}

pub fn stub_record(resume: usize, failure: usize) -> Vec<u8> {
    let mut code = sites::RECORD_BYTES[..7].to_vec();
    code.extend_from_slice(&[0x48, 0x85, 0xC0, 0x74, 0]);
    code.extend_from_slice(&sites::RECORD_BYTES[7..]);
    finish_short_branches(code, &[11], resume, failure)
}

pub fn stub_array(resume: usize, failure: usize) -> Vec<u8> {
    let mut code = vec![0x48, 0x85, 0xC0, 0x74, 0];
    code.extend_from_slice(&sites::ARRAY_BYTES[..13]);
    code.extend_from_slice(&[0x73, 0]);
    finish_short_branches(code, &[4, 19], resume, failure)
}

pub fn stub_array_scan(resume: usize, failure: usize) -> Vec<u8> {
    let mut code = sites::ARRAY_SCAN_BYTES[..7].to_vec();
    code.extend_from_slice(&[0x48, 0x85, 0xC0, 0x74, 0]);
    code.extend_from_slice(&sites::ARRAY_SCAN_BYTES[7..]);
    finish_short_branches(code, &[11], resume, failure)
}

// ---------------------------------------------------------------------------
// Thread-safe code replacement & process-lifetime guard installer (Windows x64)
// ---------------------------------------------------------------------------

/// Per-site outcome returned by [`install_title_crash_guards`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardInstallOutcome {
    Installed,
    AlreadyInstalled,
    BytesMismatch,
    Skipped(&'static str),
}

/// Summary of installing all 21 title crash-site guards on `game_scarlett_master.exe` `1.0.2.1`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrashGuardReport {
    pub installed: u32,
    pub already_installed: u32,
    pub skipped: u32,
    pub details: Vec<(&'static str, GuardInstallOutcome)>,
}

impl CrashGuardReport {
    fn record(&mut self, name: &'static str, outcome: GuardInstallOutcome) {
        match outcome {
            GuardInstallOutcome::Installed => self.installed += 1,
            GuardInstallOutcome::AlreadyInstalled => self.already_installed += 1,
            GuardInstallOutcome::BytesMismatch | GuardInstallOutcome::Skipped(_) => {
                self.skipped += 1;
            }
        }
        self.details.push((name, outcome));
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod win_patch {
    use super::*;
    #[cfg(test)]
    use std::ffi::c_void;
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
        },
        System::{
            Diagnostics::Debug::{CONTEXT, FlushInstructionCache, GetThreadContext},
            Memory::{
                MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
                VirtualAlloc, VirtualFree, VirtualProtect,
            },
            Threading::{
                GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetExitCodeThread,
                OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
                THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
            },
        },
    };

    const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;

    #[repr(C)]
    struct ThreadEntry32 {
        dw_size: u32,
        cnt_usage: u32,
        th32_thread_id: u32,
        th32_owner_process_id: u32,
        tp_base_pri: i32,
        tp_delta_pri: i32,
        dw_flags: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> HANDLE;
        fn Thread32First(h_snapshot: HANDLE, lpte: *mut ThreadEntry32) -> i32;
        fn Thread32Next(h_snapshot: HANDLE, lpte: *mut ThreadEntry32) -> i32;
    }

    struct PeerThread {
        handle: HANDLE,
        held: bool,
    }
    struct PeerThreads(Vec<PeerThread>);

    #[repr(C, align(16))]
    struct AlignedContext(CONTEXT);

    impl Drop for PeerThreads {
        fn drop(&mut self) {
            for t in self.0.iter().rev() {
                unsafe {
                    if t.held {
                        ResumeThread(t.handle);
                    }
                    CloseHandle(t.handle);
                }
            }
        }
    }

    /// Replaces `bytes.len()` executable bytes at `at` while all peer threads are suspended and
    /// verified not to have `RIP` inside `[at, at + bytes.len())`.
    ///
    /// # Safety
    /// `at` must point to mapped executable memory readable for `expected.len()` and writable for
    /// `bytes.len()` once `VirtualProtect` succeeds.
    pub unsafe fn replace_code(
        at: *mut u8,
        expected: &[u8],
        bytes: &[u8],
    ) -> Result<(), &'static str> {
        unsafe {
            let mut threads = PeerThreads(Vec::new());
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap == INVALID_HANDLE_VALUE {
                return Err("thread snapshot failed");
            }
            let mut entry: ThreadEntry32 = core::mem::zeroed();
            entry.dw_size = size_of::<ThreadEntry32>() as u32;
            let mut more = Thread32First(snap, &mut entry);
            if more == 0 {
                CloseHandle(snap);
                return Err("thread enumeration failed");
            }
            let process = GetCurrentProcessId();
            let current = GetCurrentThreadId();
            while more != 0 {
                if entry.th32_owner_process_id == process && entry.th32_thread_id != current {
                    let handle = OpenThread(
                        THREAD_GET_CONTEXT
                            | THREAD_SUSPEND_RESUME
                            | THREAD_QUERY_LIMITED_INFORMATION,
                        0,
                        entry.th32_thread_id,
                    );
                    if handle.is_null() {
                        if GetLastError() != ERROR_INVALID_PARAMETER {
                            CloseHandle(snap);
                            return Err("peer thread could not be opened");
                        }
                    } else {
                        threads.0.push(PeerThread {
                            handle,
                            held: false,
                        });
                    }
                }
                more = Thread32Next(snap, &mut entry);
            }
            CloseHandle(snap);

            for t in &mut threads.0 {
                if SuspendThread(t.handle) == u32::MAX {
                    let mut exit = 259;
                    if GetExitCodeThread(t.handle, &mut exit) != 0 && exit != 259 {
                        continue;
                    }
                    return Err("peer thread could not be stopped");
                }
                t.held = true;
            }

            let mut context: AlignedContext = core::mem::zeroed();
            context.0.ContextFlags = 0x100001; // AMD64 CONTEXT_CONTROL
            for t in &threads.0 {
                if !t.held {
                    continue;
                }
                if GetThreadContext(t.handle, &mut context.0) == 0 {
                    let mut exit = 259;
                    if GetExitCodeThread(t.handle, &mut exit) != 0 && exit != 259 {
                        continue;
                    }
                    return Err("peer context could not be read");
                }
                if (at as usize..at as usize + bytes.len()).contains(&(context.0.Rip as usize)) {
                    return Err("peer RIP inside patch site");
                }
            }

            if core::slice::from_raw_parts(at, expected.len()) != expected {
                return Err("code changed during installation");
            }
            let mut old = 0u32;
            if VirtualProtect(at.cast(), bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return Err("VirtualProtect RWX failed");
            }
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
            let mut unused = 0u32;
            let protected = VirtualProtect(at.cast(), bytes.len(), old, &mut unused);
            let flushed = FlushInstructionCache(GetCurrentProcess(), at.cast(), bytes.len());
            if protected == 0 || flushed == 0 {
                return Err("guard installed but restore/flush failed");
            }
            Ok(())
        }
    }

    pub fn patch_site(
        at: usize,
        expect: &[u8],
        len: usize,
        stub: &[u8],
    ) -> GuardInstallOutcome {
        if len < 14 || len < expect.len() || at < USER_MIN_ADDR {
            return GuardInstallOutcome::Skipped("invalid site parameters");
        }
        let mut current = vec![0u8; len];
        if !crate::mem::veh_read_bytes(at, &mut current) {
            return GuardInstallOutcome::Skipped("site unreadable");
        }
        if current[..2] == [0xFF, 0x25] {
            return GuardInstallOutcome::AlreadyInstalled;
        }
        if current[..expect.len()] != *expect {
            return GuardInstallOutcome::BytesMismatch;
        }
        unsafe {
            let mem = VirtualAlloc(
                core::ptr::null(),
                stub.len(),
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
            .cast::<u8>();
            if mem.is_null() {
                return GuardInstallOutcome::Skipped("VirtualAlloc failed");
            }
            core::ptr::copy_nonoverlapping(stub.as_ptr(), mem, stub.len());
            if FlushInstructionCache(GetCurrentProcess(), mem.cast(), stub.len()) == 0 {
                VirtualFree(mem.cast(), 0, MEM_RELEASE);
                return GuardInstallOutcome::Skipped("FlushInstructionCache failed");
            }
            let mut old = 0u32;
            if VirtualProtect(mem.cast(), stub.len(), PAGE_EXECUTE_READ, &mut old) == 0 {
                VirtualFree(mem.cast(), 0, MEM_RELEASE);
                return GuardInstallOutcome::Skipped("VirtualProtect RX failed");
            }
            let mut over = vec![0x90u8; len];
            over[..14].copy_from_slice(&emit_abs_jump(mem as usize));
            match replace_code(at as *mut u8, &current, &over) {
                Ok(()) => GuardInstallOutcome::Installed,
                Err(reason) => GuardInstallOutcome::Skipped(reason),
            }
        }
    }

    pub fn verify_context_bytes(addr: usize, expect: &[u8]) -> bool {
        let mut buf = vec![0u8; expect.len()];
        crate::mem::veh_read_bytes(addr, &mut buf) && buf == expect
    }

    #[cfg(test)]
    pub(super) fn alloc_exec_page(len: usize) -> *mut u8 {
        unsafe {
            VirtualAlloc(
                core::ptr::null::<c_void>(),
                len,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
            .cast::<u8>()
        }
    }

    #[cfg(test)]
    pub(super) unsafe fn free_exec_page(ptr: *mut u8) {
        unsafe {
            VirtualFree(ptr.cast(), 0, MEM_RELEASE);
        }
    }

    #[cfg(test)]
    pub(super) unsafe fn flush_exec(ptr: *mut u8, len: usize) -> bool {
        unsafe { FlushInstructionCache(GetCurrentProcess(), ptr.cast(), len) != 0 }
    }
}

/// Installs all 21 byte-verified 1.0.2.1 title crash-site guards onto `title_base`.
///
/// Safe to call multiple times (idempotent) and safe on mismatched builds (every site verifies
/// exact expected bytes before writing).
#[cfg(all(windows, target_arch = "x86_64"))]
pub fn install_title_crash_guards(title_base: u64) -> CrashGuardReport {
    let mut report = CrashGuardReport::default();
    if title_base < USER_MIN_ADDR as u64 {
        report.record("title_base", GuardInstallOutcome::Skipped("invalid title_base"));
        return report;
    }
    let base = title_base as usize;

    report.record(
        "list_walk",
        win_patch::patch_site(
            base + sites::LIST_WALK_AT,
            &sites::LIST_WALK_EXPECT,
            sites::LIST_WALK_LEN,
            &stub_list_walk(base + sites::LIST_WALK_FINISHED, base + sites::LIST_WALK_NEXT),
        ),
    );
    report.record(
        "vehicle_search_seats",
        win_patch::patch_site(
            base + sites::SEAT_FILTER_AT,
            &sites::SEAT_FILTER_EXPECT,
            sites::SEAT_FILTER_EXPECT.len(),
            &emit_abs_jump(base + sites::SEAT_FILTER_DONE),
        ),
    );
    report.record(
        "part_update",
        win_patch::patch_site(
            base + sites::PART_UPDATE_AT,
            &sites::PART_UPDATE_EXPECT,
            sites::PART_UPDATE_EXPECT.len(),
            &stub_guard_part(base + sites::PART_UPDATE_AT, &sites::PART_UPDATE_EXPECT),
        ),
    );
    report.record(
        "empty_getter",
        win_patch::patch_site(
            base + sites::EMPTY_GETTER_AT,
            &sites::EMPTY_GETTER_EXPECT,
            sites::EMPTY_GETTER_EXPECT.len(),
            &stub_empty_getter(),
        ),
    );
    report.record(
        "part_place",
        win_patch::patch_site(
            base + sites::PART_PLACE_AT,
            &sites::PART_PLACE_EXPECT,
            sites::PART_PLACE_EXPECT.len(),
            &stub_guard_part(base + sites::PART_PLACE_AT, &sites::PART_PLACE_EXPECT),
        ),
    );
    report.record(
        "vehicle_update_lookup",
        win_patch::patch_site(
            base + sites::VEHICLE_AT,
            &sites::VEHICLE_BYTES,
            sites::VEHICLE_BYTES.len(),
            &stub_vehicle(
                base + sites::VEHICLE_AT + sites::VEHICLE_BYTES.len(),
                base + sites::VEHICLE_FAIL,
            ),
        ),
    );
    report.record(
        "update_allocation",
        win_patch::patch_site(
            base + sites::SETUP_AT,
            &sites::SETUP_BYTES,
            sites::SETUP_BYTES.len(),
            &stub_setup(
                base + sites::SETUP_AT + sites::SETUP_BYTES.len(),
                base + sites::SETUP_FAIL,
            ),
        ),
    );
    report.record(
        "update_record",
        win_patch::patch_site(
            base + sites::RECORD_AT,
            &sites::RECORD_BYTES,
            sites::RECORD_BYTES.len(),
            &stub_record(
                base + sites::RECORD_AT + sites::RECORD_BYTES.len(),
                base + sites::SETUP_FAIL,
            ),
        ),
    );
    report.record(
        "update_array",
        win_patch::patch_site(
            base + sites::ARRAY_AT,
            &sites::ARRAY_BYTES,
            sites::ARRAY_BYTES.len(),
            &stub_array(
                base + sites::ARRAY_AT + sites::ARRAY_BYTES.len(),
                base + sites::ARRAY_FAIL,
            ),
        ),
    );
    report.record(
        "update_array_scan",
        win_patch::patch_site(
            base + sites::ARRAY_SCAN_AT,
            &sites::ARRAY_SCAN_BYTES,
            sites::ARRAY_SCAN_BYTES.len(),
            &stub_array_scan(
                base + sites::ARRAY_SCAN_AT + sites::ARRAY_SCAN_BYTES.len(),
                base + sites::ARRAY_FAIL,
            ),
        ),
    );
    if win_patch::verify_context_bytes(
        base + sites::BOUNDARY_PROLOGUE_AT,
        &sites::BOUNDARY_PROLOGUE,
    ) {
        report.record(
            "vehicle_update_boundary",
            win_patch::patch_site(
                base + sites::BOUNDARY_AT,
                &sites::BOUNDARY_BYTES,
                sites::BOUNDARY_BYTES.len(),
                &stub_boundary(
                    base + sites::BOUNDARY_AT + sites::BOUNDARY_BYTES.len(),
                    base + sites::VEH_LOOKUP_FN,
                    base + sites::BOUNDARY_FIRST_FN,
                    base + sites::BOUNDARY_SECOND_FN,
                ),
            ),
        );
    } else {
        report.record(
            "vehicle_update_boundary",
            GuardInstallOutcome::Skipped("prologue changed"),
        );
    }
    report.record(
        "vehicle_later_consumer",
        win_patch::patch_site(
            base + sites::SECOND_VEHICLE_AT,
            &sites::SECOND_VEHICLE_BYTES,
            sites::SECOND_VEHICLE_BYTES.len(),
            &stub_second_vehicle(
                base + sites::SECOND_VEHICLE_AT + sites::SECOND_VEHICLE_BYTES.len(),
                base + sites::SECOND_VEHICLE_FAIL,
                base + sites::VEH_LOOKUP_FN,
            ),
        ),
    );
    report.record(
        "vehicle_motion_boundary",
        win_patch::patch_site(
            base + sites::MOTION_ENTRY_AT,
            &sites::MOTION_ENTRY_BYTES,
            sites::MOTION_ENTRY_BYTES.len(),
            &stub_motion_entry(
                base + sites::MOTION_ENTRY_AT + sites::MOTION_ENTRY_BYTES.len(),
                base + sites::VEH_LOOKUP_FN,
            ),
        ),
    );
    report.record(
        "vehicle_motion_consumer",
        win_patch::patch_site(
            base + sites::MOTION_AT,
            &sites::MOTION_BYTES,
            sites::MOTION_BYTES.len(),
            &stub_motion(
                base + sites::MOTION_AT + sites::MOTION_BYTES.len(),
                base + sites::MOTION_FAIL,
                base + sites::VEH_LOOKUP_FN,
            ),
        ),
    );
    report.record(
        "vehicle_part_set",
        win_patch::patch_site(
            base + sites::PARTS_AT,
            &sites::PARTS_BYTES,
            sites::PARTS_BYTES.len(),
            &stub_parts(base + sites::PARTS_AT + sites::PARTS_BYTES.len()),
        ),
    );
    report.record(
        "vehicle_collision_target",
        win_patch::patch_site(
            base + sites::COLLISION_AT,
            &sites::COLLISION_BYTES,
            sites::COLLISION_BYTES.len(),
            &stub_collision(
                base + sites::COLLISION_AT + sites::COLLISION_BYTES.len(),
                base + sites::COLLISION_COMMON,
                base + sites::VEH_LOOKUP_FN,
            ),
        ),
    );
    if win_patch::verify_context_bytes(base + sites::STEER_ENTRY_AT, &sites::STEER_ENTRY)
        && win_patch::verify_context_bytes(base + sites::STEER_EXIT_AT, &sites::STEER_EXIT)
    {
        report.record(
            "vehicle_part_physics",
            win_patch::patch_site(
                base + sites::STEER_AT,
                &sites::STEER_BYTES,
                sites::STEER_BYTES.len(),
                &stub_steer(
                    base + sites::STEER_AT + sites::STEER_BYTES.len(),
                    base + sites::STEER_EXIT_AT,
                ),
            ),
        );
    } else {
        report.record(
            "vehicle_part_physics",
            GuardInstallOutcome::Skipped("frame changed"),
        );
    }
    if win_patch::verify_context_bytes(base + sites::LINK_GONE, &sites::LINK_GONE_BYTES) {
        report.record(
            "linked_object",
            win_patch::patch_site(
                base + sites::LINK_AT,
                &sites::LINK_BYTES,
                sites::LINK_BYTES.len(),
                &stub_link(
                    base + sites::LINK_AT + sites::LINK_BYTES.len(),
                    base + sites::LINK_GONE,
                ),
            ),
        );
    } else {
        report.record("linked_object", GuardInstallOutcome::Skipped("way out changed"));
    }
    if win_patch::verify_context_bytes(base + sites::GROUND_NONE, &sites::GROUND_NONE_BYTES) {
        report.record(
            "ground_check",
            win_patch::patch_site(
                base + sites::GROUND_AT,
                &sites::GROUND_BYTES,
                sites::GROUND_BYTES.len(),
                &stub_ground(
                    base + sites::GROUND_AT + sites::GROUND_BYTES.len(),
                    base + sites::GROUND_NONE,
                ),
            ),
        );
    } else {
        report.record("ground_check", GuardInstallOutcome::Skipped("way out changed"));
    }
    report.record(
        "world_unload",
        win_patch::patch_site(
            base + sites::DESTROY_AT,
            &sites::DESTROY_BYTES,
            sites::DESTROY_BYTES.len(),
            &stub_destroy(
                base + sites::DESTROY_AT + sites::DESTROY_BYTES.len(),
                base + sites::REGISTERED,
            ),
        ),
    );
    if win_patch::verify_context_bytes(base + sites::CONTACT_EMPTY, &sites::CONTACT_EMPTY_BYTES)
        && win_patch::verify_context_bytes(base + sites::CONTACT_ARGS_AT, &sites::CONTACT_ARGS)
        && win_patch::verify_context_bytes(base + sites::CONTACT_ZERO_AT, &sites::CONTACT_ZERO)
    {
        report.record(
            "vehicle_contact_surface",
            win_patch::patch_site(
                base + sites::CONTACT_AT,
                &sites::CONTACT_BYTES,
                sites::CONTACT_BYTES.len(),
                &stub_contact(
                    base + sites::CONTACT_AT + sites::CONTACT_BYTES.len(),
                    base + sites::CONTACT_EMPTY,
                    base + sites::CONTACT_SAMPLER,
                ),
            ),
        );
    } else {
        report.record(
            "vehicle_contact_surface",
            GuardInstallOutcome::Skipped("context changed"),
        );
    }

    report
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub fn install_title_crash_guards(_title_base: u64) -> CrashGuardReport {
    CrashGuardReport::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_ledger_blocks_retry_for_10s_and_distinguishes_slot_generation() {
        let mut ledger = DeleteLedger::default();
        let t0 = Instant::now();
        let key_a = (0x2000_0100, 0x8002_0000);
        let key_a_reused = (0x2000_0100, 0x8004_0000);

        assert!(ledger.can_delete(key_a, t0));
        ledger.record_deleted(key_a, t0);
        assert!(!ledger.can_delete(key_a, t0));
        assert!(!ledger.can_delete(key_a, t0 + Duration::from_secs(9)));
        assert!(
            ledger.can_delete(key_a_reused, t0),
            "reused pool slot with new generation must not be blocked"
        );
        assert!(
            ledger.can_delete(key_a, t0 + DELETE_RETRY_COOLDOWN),
            "retry allowed after 10 s cooldown"
        );

        ledger.prune(t0 + DELETE_RETRY_COOLDOWN);
        assert!(ledger.is_empty());
    }

    #[test]
    fn id_box_validator_rejects_zero() {
        assert!(!validate_create_ped_id_box(0));
        assert!(validate_create_ped_id_box(SAFE_CREATE_PED_ID_BOX));
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn replace_code_and_empty_getter_stub_execute_safely() {
        let p = win_patch::alloc_exec_page(4096);
        assert!(!p.is_null());
        unsafe {
            // 1. Verify replace_code atomic swap & mismatch rejection.
            let first = [0xB8u8, 1, 0, 0, 0, 0xC3];
            let second = [0xB8u8, 2, 0, 0, 0, 0xC3];
            core::ptr::copy_nonoverlapping(first.as_ptr(), p, first.len());
            assert!(win_patch::flush_exec(p, first.len()));
            let f: extern "system" fn() -> u32 = core::mem::transmute(p);
            assert_eq!(f(), 1);
            win_patch::replace_code(p, &first, &second).expect("replace_code");
            assert_eq!(f(), 2);
            assert_eq!(
                win_patch::replace_code(p, &first, &second),
                Err("code changed during installation")
            );

            // 2. Verify empty_getter stub handles null rcx, null [rcx+0x68], and valid float.
            let getter_ptr = p.add(128);
            let stub = stub_empty_getter();
            core::ptr::copy_nonoverlapping(stub.as_ptr(), getter_ptr, stub.len());
            assert!(win_patch::flush_exec(getter_ptr, stub.len()));
            let g: extern "system" fn(usize) -> f32 = core::mem::transmute(getter_ptr);
            assert_eq!(g(0), 0.0, "null rcx returns 0.0");

            let mut obj = [0usize; 0x70 / 8];
            assert_eq!(g(obj.as_ptr() as usize), 0.0, "null [rcx+0x68] returns 0.0");

            let mut inner = [0.0f32; 0x50 / 4];
            inner[0x40 / 4] = 42.5;
            obj[0x68 / 8] = inner.as_ptr() as usize;
            assert_eq!(g(obj.as_ptr() as usize), 42.5, "valid getter returns float");

            win_patch::free_exec_page(p);
        }
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn destroy_guard_skips_unregistered_and_continues_for_registered() {
        extern "system" fn fake_registered(handle: u32) -> u8 {
            u8::from(handle != 7)
        }
        let p = win_patch::alloc_exec_page(512);
        assert!(!p.is_null());
        unsafe {
            let resume = p.add(64);
            let on = [0x89u8, 0xF0, 0x48, 0x83, 0xC4, 0x30, 0x5B, 0x5F, 0x5E, 0xC3];
            let stub = stub_destroy(resume as usize, fake_registered as *const () as usize);
            core::ptr::copy_nonoverlapping(on.as_ptr(), resume, on.len());
            core::ptr::copy_nonoverlapping(stub.as_ptr(), p.add(128), stub.len());
            let jump = emit_abs_jump(p.add(128) as usize);
            core::ptr::copy_nonoverlapping(jump.as_ptr(), p, jump.len());
            assert!(win_patch::flush_exec(p, 512));

            let f: extern "system" fn(u32) -> u64 = core::mem::transmute(p);
            assert_eq!(f(7) & 0xFF, 0, "unregistered handle returns cleanly without int3");
            assert_eq!(f(0x1234), 0x1234, "registered handle continues");

            win_patch::free_exec_page(p);
        }
    }
}
