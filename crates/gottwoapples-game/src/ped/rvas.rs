//! Verified 1.0.2.1 (`game_scarlett_master.exe`) RVA constants, struct offsets,
//! and 16-byte-aligned engine ABI parameter structs for on-foot player sync.
//!
//! Every RVA is resolved at runtime via `rvas.get("key").unwrap_or(CONST)` so
//! external `rvas.json` overrides always win without editing `config/rvas.json`.
//! Unextracted / unverified natives default to `0` (`None` via
//! [`resolve_optional_rva`]) and are guarded behind the
//! `ped-experimental-natives` feature flag (off by default).

use crate::entity::ScriptHandle;
use crate::rva::RvaTable;

// ---------------------------------------------------------------------------
// Compile-time feature gate for unverified / experimental natives (default OFF)
// ---------------------------------------------------------------------------

/// `true` only when compiled with `--cfg feature="ped-experimental-natives"`.
/// Defaults to `false` so unverified natives listed in S4 B.3 (Tests B2–B6) and
/// S4 C.3 (Test C3) are never invoked on production builds unless explicitly
/// opted into.
#[allow(unexpected_cfgs)]
pub const EXPERIMENTAL_NATIVES_ENABLED: bool = cfg!(feature = "ped-experimental-natives");

// ---------------------------------------------------------------------------
// RVA lookup helpers
// ---------------------------------------------------------------------------

/// Resolves an RVA from `rvas.json`, falling back to a verified 1.0.2.1 constant.
#[inline]
pub fn resolve_rva(rvas: &RvaTable, key: &str, fallback: u64) -> u64 {
    rvas.get(key).unwrap_or(fallback)
}

/// Resolves an optional RVA from `rvas.json` with no hardcoded fallback (`None`
/// if absent or `0`). Used for unextracted natives whose handler RVAs are known
/// in S4 B.3 but whose inner implementation RVAs are not yet extracted.
#[inline]
pub fn resolve_optional_rva(rvas: &RvaTable, key: &str) -> Option<u64> {
    rvas.get(key)
}

// ---------------------------------------------------------------------------
// Verified 1.0.2.1 RVA constants (sourced from S4 Part B/C, loco2, sync-state)
// ---------------------------------------------------------------------------

/// S4 B.2: ECS ped shooting / climbing / vaulting / falling component getter
/// `(u32 ent_id) -> comp*`. One lookup exposes 4 P0/P1 predicates via direct
/// memory reads (`+0xE45`, `+0xE58`, `+0xE59`, `+0xE5B`).
pub const RVA_PED_SHOOTING_COMP: u64 = 0x04FA_1860;
/// S4 B.2: Byte offset inside `ped_shooting_comp` for `IS_PED_CLIMBING` (`& 0x04`).
pub const OFF_SHOOTING_COMP_CLIMBING: u64 = 0x0E45;
pub const MASK_SHOOTING_COMP_CLIMBING: u8 = 0x04;
/// S4 B.2: Byte offset inside `ped_shooting_comp` for `IS_PED_SHOOTING` (`& 0x02`).
pub const OFF_SHOOTING_COMP_SHOOTING: u64 = 0x0E58;
pub const MASK_SHOOTING_COMP_SHOOTING: u8 = 0x02;
/// S4 B.2: Byte offset inside `ped_shooting_comp` for `IS_PED_VAULTING` (`& 0x01`).
pub const OFF_SHOOTING_COMP_VAULTING: u64 = 0x0E59;
pub const MASK_SHOOTING_COMP_VAULTING: u8 = 0x01;
/// S4 B.2: Byte offset inside `ped_shooting_comp` for `IS_PED_FALLING` (`& 0x40`).
pub const OFF_SHOOTING_COMP_FALLING: u64 = 0x0E5B;
pub const MASK_SHOOTING_COMP_FALLING: u8 = 0x40;

/// S4 B.2 / B.3 (`rvas.json:529`): `get_ped_ragdoll_comp(u32 ent_id) -> comp*`.
/// Byte `+0x234` holds `IS_ENTITY_IN_AIR` (`& 0x10`) and `IS_PED_SWIMMING` (`& 0x40`).
pub const RVA_GET_PED_RAGDOLL_COMP: u64 = 0x04E6_3D10;
pub const OFF_RAGDOLL_COMP_FLAGS: u64 = 0x0234;
pub const MASK_RAGDOLL_COMP_IN_AIR: u8 = 0x10;
pub const MASK_RAGDOLL_COMP_SWIMMING: u8 = 0x40;

/// S4 B.2 / B.3 (`rvas.json:959`): `ped_ragdoll_state_comp(u32 ent_id) -> comp*`.
/// `u32[+0x4AC] & 0xF == 6` means ragdolling (`IS_PED_RAGDOLL`).
pub const RVA_PED_RAGDOLL_STATE_COMP: u64 = 0x050F_21C0;
pub const OFF_RAGDOLL_STATE_WORD: u64 = 0x04AC;
pub const RAGDOLL_STATE_RAGDOLLING: u32 = 6;

/// S4 B.2 (`rvas.json:912`): `get_ped_loco_comp(u32 ent_id) -> comp*`.
/// `+0x14` current stance (`0..=4`), `+0x18` target stance (`0..=4`),
/// `+0x1490` live 2D MoveBlendRatio vector, `+0x1D1C`/`+0x1D20` move-rate override.
pub const RVA_GET_PED_LOCO_COMP: u64 = 0x04D9_F7C0;
pub const OFF_LOCO_STANCE_CURRENT: u64 = 0x0014;
pub const OFF_LOCO_STANCE_TARGET: u64 = 0x0018;
pub const OFF_LOCO_LIVE_MBR_VEC2: u64 = 0x1490;
pub const OFF_LOCO_MOVE_RATE_VAL: u64 = 0x1D1C;
pub const OFF_LOCO_MOVE_RATE_ENABLE: u64 = 0x1D20;

/// S4 B.2: `entity_water_comp(u32 ent_id) -> comp*`, `f32[+0x44] == 1.0` underwater.
pub const RVA_ENTITY_WATER_COMP: u64 = 0x04DD_1230;
pub const OFF_WATER_COMP_SUBMERGED: u64 = 0x0044;

/// S4 B.2 / B.3 (`rvas.json:1048`): `PED::GET_PED_CURRENT_MOVE_BLEND_RATIO(CPed*, *mut f32, *mut f32) -> u8`.
pub const RVA_GET_PED_CURRENT_MBR: u64 = 0x04BE_9FE0;
/// S4 B.3: `TASK::GET_PED_DESIRED_MOVE_BLEND_RATIO(CPed*) -> f32` (handler `0x044BF300`).
pub const RVA_GET_PED_DESIRED_MBR: u64 = 0x044F_5840;
/// S4 B.3 (`rvas.json:1015`): `TASK::SET_PED_DESIRED_MOVE_BLEND_RATIO(CPed*, f32)`.
pub const RVA_SET_PED_DESIRED_MBR: u64 = 0x044E_DB50;
/// S4 B.3 (`rvas.json:1041`): `CTravelSpeed::SpeedToMBR(u32 ent_id, f32 mps, *const c_void) -> f32`.
pub const RVA_PED_SPEED_TO_MBR_INNER: u64 = 0x051F_7CD0;
/// S4 B.3 (`rvas.json:1040`): `TASK::_UPDATE_PED_TASK_TRAVEL_SPEED(CPed*, *const ScriptTravelSpeed)`.
pub const RVA_UPDATE_PED_TASK_TRAVEL_SPEED: u64 = 0x044D_2180;

/// S4 B.3 (`rvas.json:1024`): `PED::IS_PED_JUMPING(CPed*) -> u8`.
pub const RVA_PED_IS_JUMPING: u64 = 0x04BE_7660;
/// S4 B.3 (`rvas.json:1077`): `PED::IS_PED_CLIMBING(CPed*) -> u8`.
pub const RVA_PED_IS_CLIMBING: u64 = 0x0214_4F70;
/// S4 B.3 (`rvas.json:1078`): `PED::IS_PED_VAULTING(CPed*) -> u8`.
pub const RVA_PED_IS_VAULTING: u64 = 0x00FC_4250;
/// S4 B.3 (`rvas.json:1079`): `PED::IS_PED_FALLING(CPed*) -> u8`.
pub const RVA_PED_IS_FALLING: u64 = 0x0214_4E40;
/// High-confidence 1.0.2.1 RVA (`TASK::IS_PED_GETTING_UP` handler `0x044C0660` -> `call 0x05E53590`):
/// `(CPed*) -> u8` inner predicate verified directly in `game_scarlett_master.exe` (null-safe,
/// no `scrThread` dependency).
pub const RVA_PED_IS_GETTING_UP: u64 = 0x05E5_3590;
/// Verified 1.0.2.1 RVA (`rvas.json:785`): `is_ped_dead(u32 ent_id) -> u8`.
pub const RVA_IS_PED_DEAD: u64 = 0x04E3_FA30;
/// S4 B.3 (`rvas.json:961`): `PED::IS_PED_SHOOTING(CPed*) -> u8`.
pub const RVA_PED_IS_SHOOTING: u64 = 0x0214_4960;
/// S4 B.3 (`rvas.json:1025`): `TASK::IS_PED_SPRINTING(CPed*) -> u8`.
pub const RVA_PED_IS_SPRINTING: u64 = 0x020F_4420;
/// S4 B.3 (`rvas.json:960`): `PED::IS_PED_SWIMMING_UNDER_WATER(CPed*) -> u8`.
pub const RVA_PED_IS_SWIMMING_UNDER_WATER: u64 = 0x0214_4910;
/// S4 B.3 (`loco2/rvas-proposed.json:24`): `PED::IS_PED_RELOADING(*const ScriptHandle) -> u8`
/// (handler `0x04BD1550`, hash `0x739BA6AEDB4EFF39`, `[comp+0x13] & 0x10`).
pub const RVA_IS_PED_RELOADING_H: u64 = 0x0214_4A40;
/// S4 B.3 (`loco2/rvas-proposed.json:23`): `WEAPON::MAKE_PED_RELOAD(CPed*) -> u8`
/// (handler `0x04A8BDA0`, hash `0x008104EC861E1AEE`). Marked **[UNVERIFIED — Test B2]** in S4 B.3;
/// gated behind `ped-experimental-natives`.
pub const RVA_MAKE_PED_RELOAD: u64 = 0x04AA_6150;

/// S4 B.3 (`rvas.json:729`): `PLAYER::IS_PLAYER_FREE_AIMING(i32 player_idx) -> u8`.
pub const RVA_IS_PLAYER_FREE_AIMING: u64 = 0x0451_5A10;
/// `rvas.json:732`: `get_player_comp(u32 ent_id) -> comp*` (lock-on aim check `[+0x10B0]+0x15FA & 1`).
pub const RVA_GET_PLAYER_COMP: u64 = 0x04DA_6540;
pub const OFF_PLAYER_COMP_TARGET_PTR: u64 = 0x10B0;
pub const OFF_PLAYER_TARGET_AIM_FLAG: u64 = 0x15FA;

/// `sync-state/NOTES.md` §4 (`PED::_GET_PED_TOTAL_ARMOUR`, handler `0x04BCDA20`):
/// `(CPed*) -> f32` total armour sum across body zones.
pub const RVA_PED_GET_TOTAL_ARMOUR: u64 = 0x05E8_F2C0;

/// `rvas.json:560, 561, 274, 280`: weapon manager & active equipped weapon hash lookup.
pub const RVA_GET_PED_WEAPON_MGR: u64 = 0x051C_ADA0;
pub const RVA_GET_CURRENT_WEAPON: u64 = 0x0509_75B0;
pub const OFF_WEP_MGR_ACTIVE_SLOT: u64 = 0x1410;
pub const OFF_WEP_ITEM_INFO_PTR: u64 = 0x0028;
pub const OFF_ITEM_INFO_HASH: u64 = 0x0020;
/// `rvas.json:446`: human unarmed weapon hash (`0x5595784F`), normalized to `0` on the wire.
pub const HASH_WEAPON_UNARMED_HUMAN: u32 = 0x5595_784F;

// ---------------------------------------------------------------------------
// Model streaming, ped creation & AI lock RVAs (S4 A.2, B.3, C.1, C.3)
// ---------------------------------------------------------------------------

/// `rvas.json:491`: `get_model_id_from_hash64(u64 hash64, *mut u32 out_mid, u32 bypass_filter)`.
pub const RVA_GET_MODEL_ID_FROM_HASH64: u64 = 0x000B_F810;
/// `rvas.json:746`: `is_model_loaded_by_id(u32 fw_model_id) -> u8`.
pub const RVA_IS_MODEL_LOADED_BY_ID: u64 = 0x005F_30E0;
/// `rvas.json:550`: `request_model_by_id(*mut u32 str_req_token, u32 fw_model_id) -> *mut u32`.
pub const RVA_REQUEST_MODEL_BY_ID: u64 = 0x03B2_5440;
/// `rvas.json:552`: `release_model_request(*mut u32 str_req_token)`.
pub const RVA_RELEASE_MODEL_REQUEST: u64 = 0x052D_56F0;
/// Invalid `fwModelId` low-22-bit sentinel.
pub const INVALID_MODEL_ID: u32 = 0x003F_FFFF;

/// `rvas.json:605-608, 538`: scrThread-free ped creation pipeline.
pub const RVA_PED_PARAMS_CTOR: u64 = 0x009A_C2E0;
pub const RVA_CREATE_PED_DIRECT: u64 = 0x03B6_A750;
pub const RVA_SET_PED_RANDOM_VARIATION: u64 = 0x0128_AC60;
pub const RVA_ADD_PED_TO_WORLD: u64 = 0x00CB_5900;
pub const RVA_RESET_ENTITY_ALPHA: u64 = 0x03C2_8C50;

/// S4 C.3 (`rvas.json:695`): `ped_set_mission_owner(CPed*, u32 owner)`.
pub const RVA_PED_SET_MISSION_OWNER: u64 = 0x00CD_D5B0;
/// S4 C.3 (`rvas.json:1019`): `PED::SET_BLOCKING_OF_NON_TEMPORARY_EVENTS(*const ScriptHandle, u8)`.
pub const RVA_SET_BLOCKING_NON_TEMP_EVENTS_H: u64 = 0x013C_E0A0;
/// S4 C.3 (`rvas.json:1018`): `PED::SET_PED_KEEP_TASK(CPed*, u8)`.
pub const RVA_SET_PED_KEEP_TASK: u64 = 0x0214_4690;
/// `rvas.json:741`: `set_ped_ai_flee_flags(CPed*, u32 flags)`.
pub const RVA_SET_PED_AI_FLEE_FLAGS: u64 = 0x02B8_38D0;

/// `rvas.json:500-503`: `CDamageProofComponent` getters/setters.
pub const RVA_SET_ENTITY_DAMAGE_PROOF: u64 = 0x0157_B6C0;
pub const RVA_GET_DAMAGE_PROOF_COMP: u64 = 0x003D_DB40;
pub const RVA_GET_OR_CREATE_DAMAGE_PROOF_COMP: u64 = 0x0157_B710;
pub const RVA_SET_DAMAGE_PROOF_COMP_FLAG: u64 = 0x003D_D960;

/// S4 C.3 (`rvas.json:549, 1021`): deferred entity destroy & ped delete-record lookup.
pub const RVA_DESTROY_ENTITY: u64 = 0x009E_A7E0;
pub const RVA_PED_DELETE_RECORD: u64 = 0x04E5_9150;
/// S4 C.3 (`vise/NOTES.md:218`): `ENTITY::SET_PED_AS_NO_LONGER_NEEDED(*mut ScriptHandle)`
/// (zeros 16B handle; **[UNVERIFIED — Test C3]** for `scrThread` TLS safety; gated behind experimental).
pub const RVA_SET_PED_AS_NO_LONGER_NEEDED: u64 = 0x0155_6AED;

/// Delete-record offsets verified in `src/coop/removal.rs` (`ped_delete_record` `0x04E59150`).
pub const OFF_PED_DEL_REC_FLAGS: u64 = 0x10;
pub const MASK_PED_DEL_REC_REMOVING: u8 = 0x06;
pub const OFF_PED_DEL_REC_QUEUED: u64 = 0x14;
/// Pool kind bits in entity ID for `CPed`.
pub const ENTITY_KIND_PED: u32 = 3;

// ---------------------------------------------------------------------------
// Movement, task, discrete-action, weapon & vehicle seat RVAs (S4 B.3 & C.3)
// ---------------------------------------------------------------------------

/// S4 B.3 (`rvas.json:1014`): `TASK::TASK_GO_STRAIGHT_TO_COORD(*const ScriptHandle, *const GoStraightParams)`.
pub const RVA_TASK_GO_STRAIGHT_TO_COORD_H: u64 = 0x044E_7260;
/// S4 B.3 (`rvas.json:1044`): `PED::SET_PED_DESIRED_HEADING(CPed*, f32 heading_rad)`.
pub const RVA_SET_PED_DESIRED_HEADING: u64 = 0x04BE_1470;
/// `rvas.json:1016`: `TASK::TASK_ACHIEVE_HEADING(*const ScriptHandle, f32 heading_rad, i32 timeout_ms)`.
pub const RVA_TASK_ACHIEVE_HEADING_H: u64 = 0x05E5_3090;
/// S4 C.2 (`rvas.json:1045`): `ENTITY::SET_ENTITY_HEADING(*const ScriptHandle, f32 heading_rad)`.
pub const RVA_SET_ENTITY_HEADING_H: u64 = 0x03C2_7550;
/// S4 B.3 (`rvas.json:1042`): `ENTITY::SET_ENTITY_COORDS_NO_OFFSET`.
pub const RVA_SET_ENTITY_COORDS_NO_OFFSET_H: u64 = 0x0587_2C60;
/// S4 B.3 (`rvas.json:1043`): `ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` (heading in rad).
pub const RVA_SET_ENTITY_COORDS_HEADING_NO_OFFSET_H: u64 = 0x01B7_4350;
/// S4 B.2 (`rvas.json:1046`): `TASK::GET_SCRIPT_TASK_STATUS(*const ScriptHandle, u32 cmd_id) -> i32`.
pub const RVA_GET_SCRIPT_TASK_STATUS_H: u64 = 0x044F_5070;
/// S4 B.4 / C.3 (`rvas.json:632`): `TASK::CLEAR_PED_TASKS(*const ScriptHandle, u8 reset_loco)`.
pub const RVA_CLEAR_PED_TASKS: u64 = 0x044F_7490;
/// S4 B.3 / B.4 / C.3 (`rvas.json:1047`): `TASK::_CLEAR_PED_TASKS_ADVANCED`.
pub const RVA_CLEAR_PED_TASKS_ADVANCED_H: u64 = 0x044F_74C0;
/// S4 B.3 / B.4 (`rvas.json:758`): `TASK::CLEAR_PED_SECONDARY_TASK(CPed*)`.
pub const RVA_CLEAR_PED_SECONDARY_TASK: u64 = 0x044F_75D0;
/// S4 B.4 (`rvas.json:759`): `TASK::CLEAR_PED_TASKS_IMMEDIATELY`.
pub const RVA_CLEAR_PED_TASKS_IMMEDIATELY: u64 = 0x01C9_7670;

/// S4 B.3 (`rvas.json:1075`): `TASK::TASK_JUMP(*const ScriptHandle)` (cmd `0x70`).
pub const RVA_TASK_JUMP_H: u64 = 0x044E_3330;
/// S4 B.3 (`rvas.json:1076`): `TASK::TASK_CLIMB(*const ScriptHandle)` (cmd `0x13`).
pub const RVA_TASK_CLIMB_H: u64 = 0x044E_B1D0;
/// S4 B.3 (`rvas.json:1023`): `PED::SET_PED_CAN_RAGDOLL(CPed*, u8)`.
pub const RVA_PED_SET_CAN_RAGDOLL_DIRECT: u64 = 0x04BE_1B40;
/// S4 B.3 (`rvas.json:712`): `GIVE_PED_NM_MESSAGE(CPed*, *const NmRagdollParams) -> u8`.
pub const RVA_GIVE_PED_NM_MESSAGE: u64 = 0x04BE_4600;
/// `rvas.json:89`: `CTaskNMRelax` hash.
pub const HASH_NM_RELAX_TASK: u32 = 0x1D38_1118;
/// S4 B.3 (`rvas.json:711`): `set_ped_stance(CPed*, u32 stance, u8 immediate)`.
pub const RVA_SET_PED_STANCE: u64 = 0x04BE_0420;
/// S4 B.3 (`rvas.json:1069`): `TASK::TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` (cmd `0x54`).
pub const RVA_TASK_GO_TO_COORD_WHILE_AIMING_H: u64 = 0x044E_65E0;
/// S4 B.3 / B.4 (`rvas.json:1071`): `MISC::SHOOT_SINGLE_BULLET_BETWEEN_COORDS` (`damage = 0`).
pub const RVA_SHOOT_SINGLE_BULLET_BETWEEN_COORDS_H: u64 = 0x03EB_4010;
/// `rvas.json:1072`: `WEAPON::GET_CURRENT_PED_WEAPON_ENTITY_INDEX(*mut ScriptHandle, CPed*, i32)`.
pub const RVA_GET_CURRENT_PED_WEAPON_ENTITY_INDEX: u64 = 0x0213_CE40;
/// `rvas.json:1068`: `HandleToEntity(*const ScriptHandle) -> CEntity*`.
pub const RVA_ENTITY_FROM_SCRIPT_HANDLE: u64 = 0x007B_A630;
/// S4 B.3 (`rvas.json:757, 724-726`): clip-dict streaming & `TASK_PLAY_ANIM`.
pub const RVA_TASK_PLAY_ANIM: u64 = 0x044F_2930;
pub const RVA_REQUEST_CLIP_DICT_BY_HASH: u64 = 0x0227_6690;
pub const RVA_IS_CLIP_DICT_LOADED: u64 = 0x002E_3FD0;
pub const RVA_RELEASE_CLIP_DICT_BY_HASH: u64 = 0x006C_4600;
/// S4 B.3 (`rvas.json:633`): `TASK::TASK_COMBAT_PED` (fallback melee/combat when experimental).
pub const RVA_TASK_COMBAT_PED: u64 = 0x044E_A980;
/// `rvas.json:721-723, 587-588, 664`: vehicle seat attach/detach & door unlock.
pub const RVA_SET_PED_INTO_VEHICLE_DIRECT: u64 = 0x04C0_3280;
pub const RVA_PED_DETACH_FROM_VEHICLE: u64 = 0x0078_D0C0;
pub const RVA_GET_VEH_SEAT_MGR: u64 = 0x04EB_3780;
pub const RVA_GET_PED_SEAT_WARP_COMP: u64 = 0x01B6_1240;
pub const RVA_WARP_PED_INTO_VEHICLE: u64 = 0x0162_8870;
pub const RVA_VEH_SET_LOCK_FLAG: u64 = 0x00FC_4FD0;
/// `rvas.json:930-931`: health component getter & setter.
pub const RVA_GET_PED_HEALTH_COMP: u64 = 0x01A5_96C0;
pub const RVA_HEALTH_COMP_SET_HEALTH: u64 = 0x0186_A850;
/// `rvas.json:1073-1074`: ammo readers for sender shot detection.
pub const RVA_GET_PED_AMMO_BY_TYPE_H: u64 = 0x05E8_BEC0;
pub const RVA_GET_PED_AMMO_TYPE_FROM_WEAPON_H: u64 = 0x05A8_C8D0;

// ---------------------------------------------------------------------------
// 16-byte-aligned RAGE ABI parameter structs (S4 B.4 Guardrail #1)
// ---------------------------------------------------------------------------

/// 16-byte-aligned all-zero [`ScriptHandle`] required by
/// `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` arg 9 (`vmovdqa xmm0, [rax]` —
/// passing NULL crashes).
pub static ZERO_SCRIPT_HANDLE: ScriptHandle = ScriptHandle([0, 0]);

/// 16-byte-aligned 4x4 float matrix for `CPedCreationParams` constructor (`0x009AC2E0`).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
pub struct Mat44(pub [f32; 16]);

/// 16-byte-aligned `0x180`-byte `CPedCreationParams` buffer for `scrThread`-free ped spawning.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct PedCreationParams {
    pub raw: [u8; 0x180],
}

impl Default for PedCreationParams {
    fn default() -> Self {
        Self { raw: [0u8; 0x180] }
    }
}

/// Verified `0x50`-byte parameter block for `TASK::TASK_GO_STRAIGHT_TO_COORD` (`0x044E7260`).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
pub struct GoStraightParams {
    pub target: [f32; 4],
    pub move_blend: f32,
    pub timeout_ms: i32,
    pub flag: u8,
    pub _pad18: [u8; 3],
    pub unknown_1c: f32,
    pub final_heading: f32,
    pub face_entity: [u32; 4],
    pub _pad34: [u32; 3],
    pub face_pos: [f32; 4],
}

/// Verified `0x90`-byte parameter block for `TASK::TASK_PLAY_ANIM` (`0x044F2930`).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
pub struct PlayAnimParams {
    pub _pad00: u64,
    pub clip_dict_hash: u32,
    pub clip_hash: u32,
    pub start_phase: f32,
    pub playback_rate: f32,
    pub weight: f32,
    pub filter_hash: u32,
    pub blend_in_delta: f32,
    pub blend_out_delta: f32,
    pub duration_ms: i32,
    pub _pad2c: [u32; 2],
    pub misc_flags: u32,
    pub anim_flags: u64,
    pub ik_or_slot_flags: u64,
    pub ai_phys_flags: u64,
    pub blend_out_alt: f32,
    pub _pad54: u32,
    pub _pad58: [u64; 7],
}

impl PlayAnimParams {
    /// Builds a `PlayAnimParams` matching the verified GTA VI 1.0.2.1 layout.
    pub fn new(
        dict_hash: u32,
        clip_hash: u32,
        looped: bool,
        upper_body: bool,
        hold_last: bool,
    ) -> Self {
        let mut anim_flags = 0u64;
        if looped {
            anim_flags |= 0x1;
        }
        if hold_last {
            anim_flags |= 0x2;
        }
        Self {
            _pad00: 0,
            clip_dict_hash: dict_hash,
            clip_hash,
            start_phase: 0.0,
            playback_rate: 1.0,
            weight: 1.0,
            filter_hash: 0,
            blend_in_delta: 8.0,
            blend_out_delta: 8.0,
            duration_ms: -1,
            _pad2c: [0, 0],
            misc_flags: 0,
            anim_flags,
            ik_or_slot_flags: u64::from(upper_body),
            ai_phys_flags: 0,
            blend_out_alt: 8.0,
            _pad54: 0,
            _pad58: [0u64; 7],
        }
    }
}

/// Verified `0x90`-byte parameter block for `GIVE_PED_NM_MESSAGE` (`0x04BE4600`).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct NmRagdollParams(pub [u8; 0x90]);

impl NmRagdollParams {
    /// Builds a relaxed NM ragdoll message (`CTaskNMRelax`).
    pub fn relax(task_hash: u32, min_ms: i32, max_ms: i32) -> Self {
        let mut buf = [0u8; 0x90];
        buf[0..4].copy_from_slice(&task_hash.to_le_bytes());
        buf[4..8].copy_from_slice(&min_ms.to_le_bytes());
        buf[8..12].copy_from_slice(&max_ms.to_le_bytes());
        Self(buf)
    }
}

/// Parameter block for `TASK::_UPDATE_PED_TASK_TRAVEL_SPEED` (`0x044D2180`,
/// `loco2/rvas-proposed.json:34`): `{ pad: u64, value: f32, mode: i32, gait: i32 }`.
/// `mode = 1` MBR, `2` normalized, `3` m/s; `gait = 5` auto.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
pub struct ScriptTravelSpeed {
    pub _pad00: u64,
    pub value: f32,
    pub mode: i32,
    pub gait: i32,
    pub _pad14: [u32; 3],
}

impl ScriptTravelSpeed {
    /// Constructs a travel-speed update in metres/second (`mode = 3, gait = 5 auto`).
    #[inline]
    pub const fn meters_per_sec(mps: f32) -> Self {
        Self {
            _pad00: 0,
            value: mps,
            mode: 3,
            gait: 5,
            _pad14: [0; 3],
        }
    }

    /// Constructs a travel-speed update in MoveBlendRatio units (`mode = 1, gait = 5 auto`).
    #[inline]
    pub const fn move_blend_ratio(mbr: f32) -> Self {
        Self {
            _pad00: 0,
            value: mbr,
            mode: 1,
            gait: 5,
            _pad14: [0; 3],
        }
    }
}

const _: () = assert!(core::mem::size_of::<Mat44>() == 0x40);
const _: () = assert!(core::mem::align_of::<Mat44>() == 16);
const _: () = assert!(core::mem::size_of::<PedCreationParams>() == 0x180);
const _: () = assert!(core::mem::align_of::<PedCreationParams>() == 16);
const _: () = assert!(core::mem::size_of::<GoStraightParams>() == 0x50);
const _: () = assert!(core::mem::align_of::<GoStraightParams>() == 16);
const _: () = assert!(core::mem::size_of::<PlayAnimParams>() == 0x90);
const _: () = assert!(core::mem::align_of::<PlayAnimParams>() == 16);
const _: () = assert!(core::mem::size_of::<NmRagdollParams>() == 0x90);
const _: () = assert!(core::mem::align_of::<NmRagdollParams>() == 16);
const _: () = assert!(core::mem::size_of::<ScriptTravelSpeed>() == 0x20);
const _: () = assert!(core::mem::align_of::<ScriptTravelSpeed>() == 16);
