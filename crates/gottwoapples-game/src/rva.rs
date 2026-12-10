//! Runtime `rvas.json` loader and typed RVA table for GotTwoApples MP.
//!
//! Lookup order (see [`RvaTable::candidate_paths`]):
//! 1. Next to the DLL: `<dll dir>\GotTwoApplesMP\rvas.json`
//! 2. LarpCity install: `<LarpRoot>\bin\GotTwoApples\rvas.json`
//! 3. Fallback config: `config/rvas.json`
//!
//! Every parsed key is stored in an internal map and exposed via
//! [`RvaTable::get`], so newly added `rvas.json` keys work immediately without
//! requiring a crate rebuild.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Runtime RVA and struct-offset table dynamically loaded from `rvas.json`.
#[derive(Clone, Debug)]
pub struct RvaTable {
    /// `true` if a `rvas.json` file was successfully read.
    pub loaded: bool,
    /// Full path of the `rvas.json` file that was loaded, if loaded from disk.
    pub source_path: Option<PathBuf>,
    /// Short display label for logs (typically the file name or `"inline"`).
    pub source_label: String,

    // -----------------------------------------------------------------------
    // Core globals (relative to `title_image_base`)
    // -----------------------------------------------------------------------
    /// Pointer to the local player `CPed*`.
    pub local_player_ped: u64,
    /// Pointer to the local player's current `CVehicle*`.
    pub current_vehicle: u64,
    /// Active camera matrix base (`Mat34V`).
    pub cam_mat_base: u64,
    /// Active camera vertical FOV in degrees (`f32`).
    pub cam_fov_deg: u64,
    /// Pointer to the `CPed` entity pool header.
    pub ped_pool: u64,
    /// Pointer to the `CVehicle` entity pool header.
    pub vehicle_pool: u64,
    /// Pointer to the `CObject` entity pool header.
    pub object_pool: u64,
    /// Pointer to the radar/map blip pool header.
    pub blip_pool: u64,
    /// Pointer to the net player pool.
    pub net_player_pool: u64,
    /// `g_Weather` structure RVA.
    pub weather_struct: u64,
    /// World clock date/time structure RVA.
    pub clock_datetime: u64,
    /// World clock pause flag RVA.
    pub clock_pause_flag: u64,
    /// World clock milliseconds per in-game minute RVA.
    pub clock_ms_per_minute: u64,
    /// Global pause-state flag RVA.
    pub g_is_game_paused: u64,
    /// Radio audio entity global RVA.
    pub g_radio_audio_entity: u64,
    /// Max wanted level global RVA.
    pub max_wanted_level: u64,
    /// Per-frame random vehicle density multiplier RVA.
    pub veh_density_random_frame: u64,
    /// Per-frame on-roads vehicle density multiplier RVA.
    pub veh_density_on_roads_frame: u64,
    /// Per-frame parked vehicle density multiplier RVA.
    pub veh_density_parked_frame: u64,
    /// Persistent random vehicle density cap RVA.
    pub veh_density_cap_random: u64,
    /// Persistent parked vehicle density cap RVA.
    pub veh_density_cap_parked: u64,
    /// Max ambient ped density global RVA.
    pub max_ambient_ped_density: u64,
    /// Ped density multipliers 1..=6.
    pub ped_density_mult_1: u64,
    pub ped_density_mult_2: u64,
    pub ped_density_mult_3: u64,
    pub ped_density_mult_4: u64,
    pub ped_density_mult_5: u64,
    pub ped_density_mult_6: u64,
    /// Entity delete queue cap RVA.
    pub entity_delete_queue_cap: u64,
    /// Co-op player blip style hash.
    pub blip_style_coop_player: u64,
    /// Co-op fallback blip style hash.
    pub blip_style_coop_fallback: u64,
    /// Police dispatch unit table RVA.
    pub dispatch_unit_table: u64,
    /// Police dispatch unit count RVA.
    pub dispatch_unit_count: u64,
    /// Relationship group hashes.
    pub rel_group_player: u32,
    pub rel_group_companion: u32,
    pub rel_group_hates_player: u32,
    pub rel_group_cop: u32,
    /// Protagonist model 64-bit hashes.
    pub protag_model_hash_0: u64,
    pub protag_model_hash_1: u64,

    // -----------------------------------------------------------------------
    // Struct field offsets (pre-populated with verified 1.0.2.1 defaults)
    // -----------------------------------------------------------------------
    /// `CEntity` -> `CBaseModelInfo*` offset (`0x20`).
    pub entity_model_info_off: u64,
    /// `CEntity` -> draw handler offset (`0x28`).
    pub entity_draw_handler: u64,
    /// `CEntity` -> entity type byte offset (`0x30`; 2=veh, 3=ped, 4=obj).
    pub entity_type: u64,
    /// `CEntity` -> `phInst*` offset (`0x38`).
    pub entity_ph_inst: u64,
    /// `CEntity` -> `Mat34V.right` vector offset (`0x40`).
    pub ped_right_vec: u64,
    /// `CEntity` -> `Mat34V.forward` vector offset (`0x50`).
    pub ped_forward_vec: u64,
    /// `CEntity` -> `Mat34V.up` vector offset (`0x60`).
    pub ped_up_vec: u64,
    /// `CEntity` -> `Mat34V.pos_packed` 32m sector XYZ offset (`0x70`).
    pub ped_pos_packed: u64,
    /// `CEntity` -> entity pool ID offset (`0x9C`).
    pub ped_entity_id: u64,
    /// `CEntity` -> flags offset (`0xB0`).
    pub entity_flags: u64,
    /// `CEntity` -> population type flags offset (`0xE8`).
    pub entity_pop_flags_off: u64,
    /// `CBaseModelInfo` -> 64-bit model hash offset (`0x60`).
    pub model_info_hash64_off: u64,
    /// `CBaseModelInfo` -> model type byte offset (`0x99`).
    pub model_info_type_byte: u64,
    /// `CVehicleModelInfo` -> vehicle type offset (`0x1DC`).
    pub model_info_veh_type: u64,
    /// Pool header -> storage pointer offset (`0x00`).
    pub pool_storage: u64,
    /// Pool header -> element size (`u32`) offset (`0x08`).
    pub pool_elem_size: u64,
    /// Pool header -> max slot count (`u32`) offset (`0x0C`).
    pub pool_max_count: u64,
    /// Pool header -> active slot count (`u32`) offset (`0x10`).
    pub pool_active_count: u64,
    /// Pool header -> flags array pointer (`*const u32`) offset (`0x28`).
    pub pool_flags: u64,
    /// Clock struct hour/minute/second offsets.
    pub clock_hour: u64,
    pub clock_minute: u64,
    pub clock_second: u64,
    /// Weather struct field offsets.
    pub weather_prev_type: u64,
    pub weather_next_type: u64,
    pub weather_interp: u64,
    pub weather_force_lock: u64,
    /// `CHealthComponent` current/max health offsets.
    pub health_comp_cur_off: u64,
    pub health_comp_max_off: u64,
    /// Vehicle seat list offset inside seat manager (`0x40`).
    pub veh_seat_list_off: u64,
    /// Vehicle siren flags offset (`0x220`).
    pub veh_siren_flags: u64,
    /// Vehicle parked component flags offset (`0x10`).
    pub veh_parked_comp_flags_off: u64,
    /// Dispatch record ped/player offsets.
    pub dispatch_rec_ped_off: u64,
    pub dispatch_rec_player_off: u64,

    // -----------------------------------------------------------------------
    // Hook callsites
    // -----------------------------------------------------------------------
    pub main_tick_callsite: u64,
    pub main_tick_orig_target: u64,
    pub pause_safe_tick_callsite: u64,
    pub pause_safe_tick_orig_target: u64,
    pub cam_update_callsite: u64,
    pub cam_update_orig_target: u64,

    // -----------------------------------------------------------------------
    // Game-thread native / engine function RVAs
    // -----------------------------------------------------------------------
    /// `GetScriptHandleForEntity(CEntity*, *mut ScriptHandle, mode=2)`.
    pub fn_get_script_handle_for_entity: u64,
    /// `EntityFromScriptHandle` RVA.
    pub fn_entity_from_script_handle: u64,
    /// `GetEntityFromHandle` RVA.
    pub fn_get_entity_from_handle: u64,
    /// `ENTITY::GET_ENTITY_SPEED_VECTOR(*mut Vec4A, *const ScriptHandle, u8)`.
    pub fn_get_entity_speed_vector: u64,
    /// `ENTITY::SET_ENTITY_VELOCITY(*const ScriptHandle, *const Vec4A)`.
    pub fn_set_entity_velocity_h: u64,
    /// Legacy 4-arg vehicle `SetEntityVelocity(ph_inst, ent_id, *const Vec4A, u8)`.
    pub fn_set_entity_velocity: u64,
    /// `CPed::TeleportInner(CPed*, *const Vec4A, heading_rad, set_heading, warp, f6, reset_cam)`.
    pub fn_ped_teleport: u64,
    /// Physics sync component lookup `(ent_id: u32) -> u64`.
    pub fn_get_phys_sync_comp: u64,
    /// Physics sync commit `(sync_comp: u64)`.
    pub fn_commit_phys_sync: u64,
    /// Physics freeze / unfreeze `(ent: u64)`.
    pub fn_phys_freeze: u64,
    pub fn_phys_unfreeze: u64,
    pub fn_set_entity_collision: u64,
    pub fn_set_entity_coords_no_offset_h: u64,
    pub fn_set_entity_coords_heading_no_offset_h: u64,
    pub fn_set_entity_heading_h: u64,
    pub fn_destroy_entity: u64,
    pub fn_ped_delete_record: u64,
    pub fn_veh_delete_record: u64,
    pub fn_get_model_id_from_hash64: u64,
    pub fn_request_model_by_id: u64,
    pub fn_has_model_loaded: u64,
    pub fn_release_model_request: u64,
    pub fn_ped_params_ctor: u64,
    pub fn_create_ped_direct: u64,
    pub fn_add_ped_to_world: u64,
    pub fn_submit_vehicle_create: u64,
    pub fn_get_ped_health_comp: u64,
    pub fn_health_comp_set_health: u64,
    pub fn_health_comp_is_dead: u64,
    pub fn_is_ped_dead: u64,
    pub fn_get_ped_ragdoll_comp: u64,
    pub fn_ped_ragdoll_state_comp: u64,
    pub fn_get_ped_loco_comp: u64,
    pub fn_get_ped_task_comp: u64,
    pub fn_get_veh_seat_mgr: u64,
    pub fn_set_ped_into_vehicle_direct: u64,
    pub fn_warp_ped_into_vehicle: u64,
    pub fn_ped_detach_from_vehicle: u64,
    pub fn_task_go_straight_to_coord_h: u64,
    pub fn_set_ped_desired_move_blend_ratio: u64,
    pub fn_get_ped_current_move_blend_ratio: u64,
    pub fn_ped_speed_to_mbr_inner: u64,
    pub fn_set_ped_desired_heading: u64,
    pub fn_clear_ped_tasks: u64,
    pub fn_clear_ped_tasks_both: u64,
    pub fn_set_blocking_of_non_temporary_events_h: u64,
    pub fn_is_ped_a_player_by_id: u64,
    pub fn_veh_steer_comp: u64,
    pub fn_veh_get_steering_from_comp: u64,
    pub fn_veh_set_steer_bias_h: u64,
    pub fn_veh_set_engine_on_h: u64,
    pub fn_veh_set_siren_h: u64,
    pub fn_veh_get_engine_health_h: u64,
    pub fn_veh_get_body_health_h: u64,
    pub fn_veh_get_petrol_tank_health_h: u64,
    pub fn_veh_set_engine_health_h: u64,
    pub fn_veh_set_body_health_h: u64,
    pub fn_veh_set_petrol_tank_health_h: u64,
    pub fn_veh_parked_comp: u64,
    pub fn_veh_is_law_enforcement_h: u64,
    pub fn_ped_is_cop_h: u64,
    pub fn_blip_add_for_entity_res: u64,
    pub fn_blip_add_for_coords_res: u64,
    pub fn_blip_destroy_res: u64,
    pub fn_blip_dtor_res: u64,
    pub fn_blip_lookup_handle: u64,
    pub fn_set_blip_coords: u64,
    pub fn_set_blip_sprite: u64,
    pub fn_set_blip_scale: u64,
    pub fn_blip_override_colour_inner: u64,
    pub fn_clock_set_time: u64,
    pub fn_clock_set_ms_per_minute: u64,
    pub fn_force_weather: u64,
    pub fn_weather_set_persist: u64,
    pub fn_weather_clear_persist: u64,
    pub fn_weather_restore_cycle: u64,
    pub fn_is_game_paused: u64,

    /// Generic `key -> u64` map populated from every numeric/hex key in `rvas.json`.
    raw_rvas: HashMap<String, u64>,
}

impl Default for RvaTable {
    fn default() -> Self {
        Self {
            loaded: false,
            source_path: None,
            source_label: String::new(),

            local_player_ped: 0,
            current_vehicle: 0,
            cam_mat_base: 0,
            cam_fov_deg: 0,
            ped_pool: 0,
            vehicle_pool: 0,
            object_pool: 0,
            blip_pool: 0,
            net_player_pool: 0,
            weather_struct: 0,
            clock_datetime: 0,
            clock_pause_flag: 0,
            clock_ms_per_minute: 0,
            g_is_game_paused: 0,
            g_radio_audio_entity: 0,
            max_wanted_level: 0,
            veh_density_random_frame: 0,
            veh_density_on_roads_frame: 0,
            veh_density_parked_frame: 0,
            veh_density_cap_random: 0,
            veh_density_cap_parked: 0,
            max_ambient_ped_density: 0,
            ped_density_mult_1: 0,
            ped_density_mult_2: 0,
            ped_density_mult_3: 0,
            ped_density_mult_4: 0,
            ped_density_mult_5: 0,
            ped_density_mult_6: 0,
            entity_delete_queue_cap: 0,
            blip_style_coop_player: 0,
            blip_style_coop_fallback: 0,
            dispatch_unit_table: 0,
            dispatch_unit_count: 0,
            rel_group_player: 0,
            rel_group_companion: 0,
            rel_group_hates_player: 0,
            rel_group_cop: 0,
            protag_model_hash_0: 0,
            protag_model_hash_1: 0,

            // Verified 1.0.2.1 struct offset defaults
            entity_model_info_off: 0x20,
            entity_draw_handler: 0x28,
            entity_type: 0x30,
            entity_ph_inst: 0x38,
            ped_right_vec: 0x40,
            ped_forward_vec: 0x50,
            ped_up_vec: 0x60,
            ped_pos_packed: 0x70,
            ped_entity_id: 0x9C,
            entity_flags: 0xB0,
            entity_pop_flags_off: 0xE8,
            model_info_hash64_off: 0x60,
            model_info_type_byte: 0x99,
            model_info_veh_type: 0x1DC,
            pool_storage: 0x00,
            pool_elem_size: 0x08,
            pool_max_count: 0x0C,
            pool_active_count: 0x10,
            pool_flags: 0x28,
            clock_hour: 0x10,
            clock_minute: 0x14,
            clock_second: 0x18,
            weather_prev_type: 0x310,
            weather_next_type: 0x314,
            weather_interp: 0x318,
            weather_force_lock: 0x350,
            health_comp_cur_off: 0x40,
            health_comp_max_off: 0x38,
            veh_seat_list_off: 0x40,
            veh_siren_flags: 0x220,
            veh_parked_comp_flags_off: 0x10,
            dispatch_rec_ped_off: 0,
            dispatch_rec_player_off: 0,

            main_tick_callsite: 0,
            main_tick_orig_target: 0,
            pause_safe_tick_callsite: 0,
            pause_safe_tick_orig_target: 0,
            cam_update_callsite: 0,
            cam_update_orig_target: 0,

            fn_get_script_handle_for_entity: 0,
            fn_entity_from_script_handle: 0,
            fn_get_entity_from_handle: 0,
            fn_get_entity_speed_vector: 0,
            fn_set_entity_velocity_h: 0,
            fn_set_entity_velocity: 0,
            fn_ped_teleport: 0,
            fn_get_phys_sync_comp: 0,
            fn_commit_phys_sync: 0,
            fn_phys_freeze: 0,
            fn_phys_unfreeze: 0,
            fn_set_entity_collision: 0,
            fn_set_entity_coords_no_offset_h: 0,
            fn_set_entity_coords_heading_no_offset_h: 0,
            fn_set_entity_heading_h: 0,
            fn_destroy_entity: 0,
            fn_ped_delete_record: 0,
            fn_veh_delete_record: 0,
            fn_get_model_id_from_hash64: 0,
            fn_request_model_by_id: 0,
            fn_has_model_loaded: 0,
            fn_release_model_request: 0,
            fn_ped_params_ctor: 0,
            fn_create_ped_direct: 0,
            fn_add_ped_to_world: 0,
            fn_submit_vehicle_create: 0,
            fn_get_ped_health_comp: 0,
            fn_health_comp_set_health: 0,
            fn_health_comp_is_dead: 0,
            fn_is_ped_dead: 0,
            fn_get_ped_ragdoll_comp: 0,
            fn_ped_ragdoll_state_comp: 0,
            fn_get_ped_loco_comp: 0,
            fn_get_ped_task_comp: 0,
            fn_get_veh_seat_mgr: 0,
            fn_set_ped_into_vehicle_direct: 0,
            fn_warp_ped_into_vehicle: 0,
            fn_ped_detach_from_vehicle: 0,
            fn_task_go_straight_to_coord_h: 0,
            fn_set_ped_desired_move_blend_ratio: 0,
            fn_get_ped_current_move_blend_ratio: 0,
            fn_ped_speed_to_mbr_inner: 0,
            fn_set_ped_desired_heading: 0,
            fn_clear_ped_tasks: 0,
            fn_clear_ped_tasks_both: 0,
            fn_set_blocking_of_non_temporary_events_h: 0,
            fn_is_ped_a_player_by_id: 0,
            fn_veh_steer_comp: 0,
            fn_veh_get_steering_from_comp: 0,
            fn_veh_set_steer_bias_h: 0,
            fn_veh_set_engine_on_h: 0,
            fn_veh_set_siren_h: 0,
            fn_veh_get_engine_health_h: 0,
            fn_veh_get_body_health_h: 0,
            fn_veh_get_petrol_tank_health_h: 0,
            fn_veh_set_engine_health_h: 0,
            fn_veh_set_body_health_h: 0,
            fn_veh_set_petrol_tank_health_h: 0,
            fn_veh_parked_comp: 0,
            fn_veh_is_law_enforcement_h: 0,
            fn_ped_is_cop_h: 0,
            fn_blip_add_for_entity_res: 0,
            fn_blip_add_for_coords_res: 0,
            fn_blip_destroy_res: 0,
            fn_blip_dtor_res: 0,
            fn_blip_lookup_handle: 0,
            fn_set_blip_coords: 0,
            fn_set_blip_sprite: 0,
            fn_set_blip_scale: 0,
            fn_blip_override_colour_inner: 0,
            fn_clock_set_time: 0,
            fn_clock_set_ms_per_minute: 0,
            fn_force_weather: 0,
            fn_weather_set_persist: 0,
            fn_weather_clear_persist: 0,
            fn_weather_restore_cycle: 0,
            fn_is_game_paused: 0,

            raw_rvas: HashMap::new(),
        }
    }
}

impl RvaTable {
    /// Loads `rvas.json` using automatic DLL directory and LarpCity root
    /// detection:
    /// 1. `<dll dir>\GotTwoApplesMP\rvas.json`
    /// 2. `<LarpRoot>\bin\GotTwoApples\rvas.json`
    /// 3. `config/rvas.json`
    pub fn load() -> Self {
        let dll_dir = current_module_dir();
        let larp_root = detect_larp_root(dll_dir.as_deref());
        Self::load_with_dirs(dll_dir.as_deref(), larp_root.as_deref())
    }

    /// Loads `rvas.json` searching the ordered candidate paths built from
    /// explicit `dll_dir` and `larp_root` directories (plus `config/rvas.json`).
    pub fn load_with_dirs(dll_dir: Option<&Path>, larp_root: Option<&Path>) -> Self {
        let candidates = Self::candidate_paths(dll_dir, larp_root);
        Self::load_from_candidates(&candidates)
    }

    /// Loads `rvas.json` from a single explicit file path.
    pub fn load_from_file(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let label = path
            .file_name()
            .map_or_else(|| "rvas.json".into(), |f| f.to_string_lossy().into_owned());
        let mut table = Self::from_json_str(&text, label);
        table.source_path = Some(path.to_path_buf());
        Some(table)
    }

    /// Builds the ordered list of candidate `rvas.json` paths:
    /// 1. `<dll_dir>\GotTwoApplesMP\rvas.json`
    /// 2. `<larp_root>\bin\GotTwoApples\rvas.json`
    /// 3. `config/rvas.json`
    pub fn candidate_paths(dll_dir: Option<&Path>, larp_root: Option<&Path>) -> Vec<PathBuf> {
        let mut out = Vec::with_capacity(4);
        let mut push_unique = |p: PathBuf| {
            if !out.contains(&p) {
                out.push(p);
            }
        };

        if let Some(dir) = dll_dir {
            push_unique(dir.join("GotTwoApplesMP").join("rvas.json"));
        }
        if let Some(root) = larp_root {
            push_unique(root.join("bin").join("GotTwoApples").join("rvas.json"));
        }
        push_unique(PathBuf::from("config").join("rvas.json"));
        out
    }

    /// Searches `candidates` in order, preferring the first readable file that
    /// contains a populated (`!= 0`) `main_tick_callsite` RVA, or falling back
    /// to the first readable file if none has `main_tick_callsite`.
    pub fn load_from_candidates(candidates: &[PathBuf]) -> Self {
        let mut best_empty: Option<(PathBuf, String)> = None;
        let mut chosen: Option<(PathBuf, String)> = None;

        for cand in candidates {
            if let Ok(text) = std::fs::read_to_string(cand) {
                let parsed = parse_all_json_hex_pairs(&text);
                if parsed.get("main_tick_callsite").copied().unwrap_or(0) != 0 {
                    chosen = Some((cand.clone(), text));
                    break;
                } else if best_empty.is_none() {
                    best_empty = Some((cand.clone(), text));
                }
            }
        }

        let Some((path, text)) = chosen.or(best_empty) else {
            return Self::default();
        };
        let label = path
            .file_name()
            .map_or_else(|| "rvas.json".into(), |f| f.to_string_lossy().into_owned());
        let mut table = Self::from_json_str(&text, label);
        table.source_path = Some(path);
        table
    }

    /// Parses an `rvas.json` string directly into a typed [`RvaTable`].
    pub fn from_json_str(text: &str, source_label: impl Into<String>) -> Self {
        let raw_rvas = parse_all_json_hex_pairs(text);
        let mut t = Self {
            loaded: true,
            source_path: None,
            source_label: source_label.into(),
            ..Self::default()
        };

        let rva = |k: &str| raw_rvas.get(k).copied().unwrap_or(0);
        let off = |k: &str, default: u64| {
            raw_rvas
                .get(k)
                .copied()
                .filter(|&v| v != 0)
                .unwrap_or(default)
        };
        let off_allow_zero = |k: &str, default: u64| raw_rvas.get(k).copied().unwrap_or(default);

        // Core globals
        t.local_player_ped = rva("local_player_ped");
        t.current_vehicle = rva("current_vehicle");
        t.cam_mat_base = rva("cam_mat_base");
        t.cam_fov_deg = rva("cam_fov_deg");
        t.ped_pool = rva("ped_pool");
        t.vehicle_pool = rva("vehicle_pool");
        t.object_pool = rva("object_pool");
        t.blip_pool = rva("blip_pool");
        t.net_player_pool = rva("net_player_pool");
        t.weather_struct = rva("weather_struct");
        t.clock_datetime = rva("clock_datetime");
        t.clock_pause_flag = rva("clock_pause_flag");
        t.clock_ms_per_minute = rva("clock_ms_per_minute");
        t.g_is_game_paused = rva("g_is_game_paused");
        t.g_radio_audio_entity = rva("g_radio_audio_entity");
        t.max_wanted_level = rva("max_wanted_level");
        t.veh_density_random_frame = rva("veh_density_random_frame");
        t.veh_density_on_roads_frame = rva("veh_density_on_roads_frame");
        t.veh_density_parked_frame = rva("veh_density_parked_frame");
        t.veh_density_cap_random = rva("veh_density_cap_random");
        t.veh_density_cap_parked = rva("veh_density_cap_parked");
        t.max_ambient_ped_density = rva("max_ambient_ped_density");
        t.ped_density_mult_1 = rva("ped_density_mult_1");
        t.ped_density_mult_2 = rva("ped_density_mult_2");
        t.ped_density_mult_3 = rva("ped_density_mult_3");
        t.ped_density_mult_4 = rva("ped_density_mult_4");
        t.ped_density_mult_5 = rva("ped_density_mult_5");
        t.ped_density_mult_6 = rva("ped_density_mult_6");
        t.entity_delete_queue_cap = rva("entity_delete_queue_cap");
        t.blip_style_coop_player = rva("blip_style_coop_player");
        t.blip_style_coop_fallback = rva("blip_style_coop_fallback");
        t.dispatch_unit_table = rva("dispatch_unit_table");
        t.dispatch_unit_count = rva("dispatch_unit_count");
        t.rel_group_player = rva("rel_group_player") as u32;
        t.rel_group_companion = rva("rel_group_companion") as u32;
        t.rel_group_hates_player = rva("rel_group_hates_player") as u32;
        t.rel_group_cop = rva("rel_group_cop") as u32;
        t.protag_model_hash_0 = rva("protag_model_hash_0");
        t.protag_model_hash_1 = rva("protag_model_hash_1");

        // Struct offsets (keeping verified 1.0.2.1 defaults when absent/zero)
        t.entity_model_info_off = off("entity_model_info_off", 0x20);
        t.entity_draw_handler = off("entity_draw_handler", 0x28);
        t.entity_type = off("entity_type", 0x30);
        t.entity_ph_inst = off("entity_ph_inst", 0x38);
        t.ped_right_vec = off("ped_right_vec", 0x40);
        t.ped_forward_vec = off("ped_forward_vec", 0x50);
        t.ped_up_vec = off("ped_up_vec", 0x60);
        t.ped_pos_packed = off("ped_pos_packed", 0x70);
        t.ped_entity_id = off("ped_entity_id", 0x9C);
        t.entity_flags = off("entity_flags", 0xB0);
        t.entity_pop_flags_off = off("entity_pop_flags_off", 0xE8);
        t.model_info_hash64_off = off("model_info_hash64_off", 0x60);
        t.model_info_type_byte = off("model_info_type_byte", 0x99);
        t.model_info_veh_type = off("model_info_veh_type", 0x1DC);
        t.pool_storage = off_allow_zero("pool_storage", 0x00);
        t.pool_elem_size = off("pool_elem_size", 0x08);
        t.pool_max_count = off("pool_max_count", 0x0C);
        t.pool_active_count = off("pool_active_count", 0x10);
        t.pool_flags = off("pool_flags", 0x28);
        t.clock_hour = off("clock_hour", 0x10);
        t.clock_minute = off("clock_minute", 0x14);
        t.clock_second = off("clock_second", 0x18);
        t.weather_prev_type = off("weather_prev_type", 0x310);
        t.weather_next_type = off("weather_next_type", 0x314);
        t.weather_interp = off("weather_interp", 0x318);
        t.weather_force_lock = off("weather_force_lock", 0x350);
        t.health_comp_cur_off = off("health_comp_cur_off", 0x40);
        t.health_comp_max_off = off("health_comp_max_off", 0x38);
        t.veh_seat_list_off = off("veh_seat_list_off", 0x40);
        t.veh_siren_flags = off("veh_siren_flags", 0x220);
        t.veh_parked_comp_flags_off = off("veh_parked_comp_flags_off", 0x10);
        t.dispatch_rec_ped_off = rva("dispatch_rec_ped_off");
        t.dispatch_rec_player_off = rva("dispatch_rec_player_off");

        // Hooks
        t.main_tick_callsite = rva("main_tick_callsite");
        t.main_tick_orig_target = rva("main_tick_orig_target");
        t.pause_safe_tick_callsite = rva("pause_safe_tick_callsite");
        t.pause_safe_tick_orig_target = rva("pause_safe_tick_orig_target");
        t.cam_update_callsite = rva("cam_update_callsite");
        t.cam_update_orig_target = rva("cam_update_orig_target");

        // Functions
        t.fn_get_script_handle_for_entity = rva("get_script_handle_for_entity");
        t.fn_entity_from_script_handle = rva("entity_from_script_handle");
        t.fn_get_entity_from_handle = rva("get_entity_from_handle");
        t.fn_get_entity_speed_vector = rva("get_entity_speed_vector");
        t.fn_set_entity_velocity_h = rva("set_entity_velocity_h");
        t.fn_set_entity_velocity = rva("set_entity_velocity");
        t.fn_ped_teleport = rva("ped_teleport");
        t.fn_get_phys_sync_comp = rva("get_phys_sync_comp");
        t.fn_commit_phys_sync = rva("commit_phys_sync");
        t.fn_phys_freeze = rva("phys_freeze");
        t.fn_phys_unfreeze = rva("phys_unfreeze");
        t.fn_set_entity_collision = rva("set_entity_collision");
        t.fn_set_entity_coords_no_offset_h = rva("set_entity_coords_no_offset_h");
        t.fn_set_entity_coords_heading_no_offset_h = rva("set_entity_coords_heading_no_offset_h");
        t.fn_set_entity_heading_h = rva("set_entity_heading_h");
        t.fn_destroy_entity = rva("destroy_entity");
        t.fn_ped_delete_record = rva("ped_delete_record");
        t.fn_veh_delete_record = rva("veh_delete_record");
        t.fn_get_model_id_from_hash64 = rva("get_model_id_from_hash64");
        t.fn_request_model_by_id = rva("request_model_by_id");
        t.fn_has_model_loaded = rva("has_model_loaded");
        t.fn_release_model_request = rva("release_model_request");
        t.fn_ped_params_ctor = rva("ped_params_ctor");
        t.fn_create_ped_direct = rva("create_ped_direct");
        t.fn_add_ped_to_world = rva("add_ped_to_world");
        t.fn_submit_vehicle_create = rva("submit_vehicle_create");
        t.fn_get_ped_health_comp = rva("get_ped_health_comp");
        t.fn_health_comp_set_health = rva("health_comp_set_health");
        t.fn_health_comp_is_dead = rva("health_comp_is_dead");
        t.fn_is_ped_dead = rva("is_ped_dead");
        t.fn_get_ped_ragdoll_comp = rva("get_ped_ragdoll_comp");
        t.fn_ped_ragdoll_state_comp = rva("ped_ragdoll_state_comp");
        t.fn_get_ped_loco_comp = rva("get_ped_loco_comp");
        t.fn_get_ped_task_comp = rva("get_ped_task_comp");
        t.fn_get_veh_seat_mgr = rva("get_veh_seat_mgr");
        t.fn_set_ped_into_vehicle_direct = rva("set_ped_into_vehicle_direct");
        t.fn_warp_ped_into_vehicle = rva("warp_ped_into_vehicle");
        t.fn_ped_detach_from_vehicle = rva("ped_detach_from_vehicle");
        t.fn_task_go_straight_to_coord_h = rva("task_go_straight_to_coord_h");
        t.fn_set_ped_desired_move_blend_ratio = rva("set_ped_desired_move_blend_ratio");
        t.fn_get_ped_current_move_blend_ratio = rva("get_ped_current_move_blend_ratio");
        t.fn_ped_speed_to_mbr_inner = rva("ped_speed_to_mbr_inner");
        t.fn_set_ped_desired_heading = rva("set_ped_desired_heading");
        t.fn_clear_ped_tasks = rva("clear_ped_tasks");
        t.fn_clear_ped_tasks_both = rva("clear_ped_tasks_both");
        t.fn_set_blocking_of_non_temporary_events_h = rva("set_blocking_of_non_temporary_events_h");
        t.fn_is_ped_a_player_by_id = rva("is_ped_a_player_by_id");
        t.fn_veh_steer_comp = rva("veh_steer_comp");
        t.fn_veh_get_steering_from_comp = rva("veh_get_steering_from_comp");
        t.fn_veh_set_steer_bias_h = rva("veh_set_steer_bias_h");
        t.fn_veh_set_engine_on_h = rva("veh_set_engine_on_h");
        t.fn_veh_set_siren_h = rva("veh_set_siren_h");
        t.fn_veh_get_engine_health_h = rva("veh_get_engine_health_h");
        t.fn_veh_get_body_health_h = rva("veh_get_body_health_h");
        t.fn_veh_get_petrol_tank_health_h = rva("veh_get_petrol_tank_health_h");
        t.fn_veh_set_engine_health_h = rva("veh_set_engine_health_h");
        t.fn_veh_set_body_health_h = rva("veh_set_body_health_h");
        t.fn_veh_set_petrol_tank_health_h = rva("veh_set_petrol_tank_health_h");
        t.fn_veh_parked_comp = rva("veh_parked_comp");
        t.fn_veh_is_law_enforcement_h = rva("veh_is_law_enforcement_h");
        t.fn_ped_is_cop_h = rva("ped_is_cop_h");
        t.fn_blip_add_for_entity_res = rva("blip_add_for_entity_res");
        t.fn_blip_add_for_coords_res = rva("blip_add_for_coords_res");
        t.fn_blip_destroy_res = rva("blip_destroy_res");
        t.fn_blip_dtor_res = rva("blip_dtor_res");
        t.fn_blip_lookup_handle = rva("blip_lookup_handle");
        t.fn_set_blip_coords = rva("set_blip_coords");
        t.fn_set_blip_sprite = rva("set_blip_sprite");
        t.fn_set_blip_scale = rva("set_blip_scale");
        t.fn_blip_override_colour_inner = rva("blip_override_colour_inner");
        t.fn_clock_set_time = rva("clock_set_time");
        t.fn_clock_set_ms_per_minute = rva("clock_set_ms_per_minute");
        t.fn_force_weather = rva("force_weather");
        t.fn_weather_set_persist = rva("weather_set_persist");
        t.fn_weather_clear_persist = rva("weather_clear_persist");
        t.fn_weather_restore_cycle = rva("weather_restore_cycle");
        t.fn_is_game_paused = rva("is_game_paused");

        t.raw_rvas = raw_rvas;
        t
    }

    /// Generic key lookup returning `Some(val)` for any non-zero RVA present
    /// in `rvas.json` (or populated on the typed struct).
    ///
    /// Adding a new key to `rvas.json` makes it immediately accessible via
    /// `table.get("my_new_key")` without changing Rust code.
    pub fn get(&self, key: &str) -> Option<u64> {
        let k = key.trim();
        if k.is_empty() {
            return None;
        }
        if let Some(&v) = self.raw_rvas.get(k) {
            return (v != 0).then_some(v);
        }
        let v = match k {
            "local_player_ped" => self.local_player_ped,
            "current_vehicle" => self.current_vehicle,
            "cam_mat_base" => self.cam_mat_base,
            "cam_fov_deg" => self.cam_fov_deg,
            "ped_pool" => self.ped_pool,
            "vehicle_pool" => self.vehicle_pool,
            "object_pool" => self.object_pool,
            "blip_pool" => self.blip_pool,
            "net_player_pool" => self.net_player_pool,
            "weather_struct" => self.weather_struct,
            "clock_datetime" => self.clock_datetime,
            "clock_pause_flag" => self.clock_pause_flag,
            "clock_ms_per_minute" => self.clock_ms_per_minute,
            "main_tick_callsite" => self.main_tick_callsite,
            "pause_safe_tick_callsite" => self.pause_safe_tick_callsite,
            "ped_right_vec" => self.ped_right_vec,
            "ped_forward_vec" => self.ped_forward_vec,
            "ped_up_vec" => self.ped_up_vec,
            "ped_pos_packed" => self.ped_pos_packed,
            "ped_entity_id" => self.ped_entity_id,
            "get_script_handle_for_entity" => self.fn_get_script_handle_for_entity,
            "get_entity_speed_vector" => self.fn_get_entity_speed_vector,
            "set_entity_velocity_h" => self.fn_set_entity_velocity_h,
            "set_entity_velocity" => self.fn_set_entity_velocity,
            "ped_teleport" => self.fn_ped_teleport,
            _ => 0,
        };
        (v != 0).then_some(v)
    }

    /// Raw lookup returning `Some(val)` even when the value in `rvas.json` is
    /// explicitly `0` (useful for zero-valued struct offsets such as
    /// `"pool_storage": "0x00"`).
    pub fn get_raw(&self, key: &str) -> Option<u64> {
        self.raw_rvas.get(key.trim()).copied()
    }

    /// Returns the number of keys parsed from `rvas.json` with non-zero values.
    pub fn populated_count(&self) -> usize {
        self.raw_rvas.values().filter(|&&v| v != 0).count()
    }
}

/// Returns the directory containing the current DLL/module on Windows.
pub fn current_module_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            GetModuleFileNameW, GetModuleHandleExW,
        };
        let mut module = core::ptr::null_mut();
        let here = current_module_dir as fn() -> Option<PathBuf> as *const u16;
        // SAFETY: `FROM_ADDRESS` resolves the module containing this function;
        // `UNCHANGED_REFCOUNT` does not increment the module reference count.
        let ok = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                here,
                &mut module,
            )
        };
        if ok != 0 && !module.is_null() {
            let mut buf = [0u16; 1024];
            // SAFETY: `buf` is writable for `buf.len()` UTF-16 code units.
            let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) }
                as usize;
            if n > 0 && n < buf.len() {
                let path = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
                if let Some(parent) = path.parent() {
                    return Some(parent.to_path_buf());
                }
            }
        }
    }
    None
}

/// Detects `<LarpRoot>` from `LARP_ROOT`, the host executable path
/// (`<LarpRoot>\bin\larp.exe`), or the DLL directory (`<LarpRoot>\mods\`).
pub fn detect_larp_root(dll_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(env_root) = std::env::var_os("LARP_ROOT").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(env_root));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let is_bin = exe_dir
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("bin"));
        if is_bin && let Some(root) = exe_dir.parent() {
            return Some(root.to_path_buf());
        }
    }
    if let Some(dir) = dll_dir {
        let is_mods = dir
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("mods"));
        if is_mods && let Some(root) = dir.parent() {
            return Some(root.to_path_buf());
        }
    }
    None
}

/// Single-pass scanner for `"key": "0x..."` and `"key": 123` pairs inside
/// `rvas.json` objects, skipping JSON arrays `[...]` so array item fields do
/// not collide with top-level/section RVA keys.
fn parse_all_json_hex_pairs(text: &str) -> HashMap<String, u64> {
    let mut map = HashMap::with_capacity(512);
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut array_depth = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'[' => {
                array_depth += 1;
                i += 1;
                continue;
            }
            b']' => {
                array_depth = array_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            b'"' => {}
            _ => {
                i += 1;
                continue;
            }
        }

        // Read quoted string.
        let key_start = i + 1;
        i += 1;
        while i < bytes.len() && bytes[i] != b'"' {
            if bytes[i] == b'\\' {
                i += 1;
            }
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key = &text[key_start..i];
        i += 1;

        if array_depth > 0 {
            continue;
        }

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b':' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'{' {
            i += 1;
            continue;
        }
        if bytes[i] == b'[' {
            array_depth += 1;
            i += 1;
            continue;
        }

        let tok_slice = if bytes[i] == b'"' {
            let vs = i + 1;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let s = &text[vs..i];
            i += 1;
            s.trim()
        } else {
            let vs = i;
            while i < bytes.len()
                && !matches!(bytes[i], b',' | b'}' | b']' | b'\n' | b'\r' | b' ' | b'\t')
            {
                i += 1;
            }
            text[vs..i].trim()
        };

        let parsed = if let Some(hex) = tok_slice
            .strip_prefix("0x")
            .or_else(|| tok_slice.strip_prefix("0X"))
        {
            u64::from_str_radix(hex, 16).ok()
        } else {
            tok_slice.parse::<u64>().ok()
        };

        if let Some(val) = parsed
            && !key.is_empty()
        {
            map.entry(key.to_owned()).or_insert(val);
        }
    }

    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "g2a_game_rva_{}_{}_{}",
                tag,
                std::process::id(),
                n
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parse_inline_and_generic_get() {
        let json = r#"{
            "globals": {
                "ped_pool": "0xabb6918",
                "vehicle_pool": "0xabbe8c8",
                "object_pool": "0xabbe2e8",
                "zero_placeholder": "0x0",
                "brand_new_mp_key": "0x12345678"
            },
            "offsets": {
                "pool_storage": "0x00",
                "pool_flags": "0x28"
            },
            "hooks": {
                "main_tick_callsite": "0x0b0c9bd"
            },
            "functions": {
                "set_entity_velocity_h": "0x05DAA7E0",
                "get_entity_speed_vector": "0x02084AF0",
                "get_script_handle_for_entity": "0x007ba600"
            },
            "builtin_cheat_vehicles": [
                { "name": "Car", "hash64": "0xdeadbeef" }
            ]
        }"#;

        let table = RvaTable::from_json_str(json, "test.json");
        assert!(table.loaded);
        assert_eq!(table.ped_pool, 0xabb6918);
        assert_eq!(table.vehicle_pool, 0xabbe8c8);
        assert_eq!(table.object_pool, 0xabbe2e8);
        assert_eq!(table.pool_storage, 0x00);
        assert_eq!(table.pool_flags, 0x28);
        assert_eq!(table.ped_pos_packed, 0x70); // verified default preserved
        assert_eq!(table.fn_set_entity_velocity_h, 0x05DAA7E0);
        assert_eq!(table.fn_get_entity_speed_vector, 0x02084AF0);

        // Generic `get()` resolves brand-new keys without code changes.
        assert_eq!(table.get("brand_new_mp_key"), Some(0x12345678));
        assert_eq!(table.get("zero_placeholder"), None);
        assert_eq!(table.get_raw("pool_storage"), Some(0));
        // Array entries must not pollute top-level RVA lookups.
        assert_eq!(table.get("hash64"), None);
    }

    #[test]
    fn lookup_order_prefers_dll_dir_then_larp_root_then_config() {
        let tmp = TempDirGuard::new("order");
        let dll_dir = tmp.0.join("mods");
        let larp_root = tmp.0.join("larp");
        let dll_rva_dir = dll_dir.join("GotTwoApplesMP");
        let larp_rva_dir = larp_root.join("bin").join("GotTwoApples");
        let fallback_cfg = tmp.0.join("config");

        std::fs::create_dir_all(&dll_rva_dir).unwrap();
        std::fs::create_dir_all(&larp_rva_dir).unwrap();
        std::fs::create_dir_all(&fallback_cfg).unwrap();

        let fallback_path = fallback_cfg.join("rvas.json");
        std::fs::write(
            &fallback_path,
            r#"{"hooks":{"main_tick_callsite":"0x111"},"globals":{"ped_pool":"0x333"}}"#,
        )
        .unwrap();

        // Candidate order: dll -> larp -> fallback.
        let cands = vec![
            dll_rva_dir.join("rvas.json"),
            larp_rva_dir.join("rvas.json"),
            fallback_path.clone(),
        ];

        // 1. Only fallback exists -> loads fallback.
        let t1 = RvaTable::load_from_candidates(&cands);
        assert_eq!(t1.ped_pool, 0x333);

        // 2. Add LarpRoot rvas.json -> LarpRoot wins over fallback.
        std::fs::write(
            larp_rva_dir.join("rvas.json"),
            r#"{"hooks":{"main_tick_callsite":"0x111"},"globals":{"ped_pool":"0x222"}}"#,
        )
        .unwrap();
        let t2 = RvaTable::load_from_candidates(&cands);
        assert_eq!(t2.ped_pool, 0x222);

        // 3. Add empty/unpopulated DLL rvas.json -> LarpRoot still wins because
        //    DLL copy lacks a non-zero `main_tick_callsite`.
        std::fs::write(
            dll_rva_dir.join("rvas.json"),
            r#"{"hooks":{"main_tick_callsite":"0x0"},"globals":{"ped_pool":"0x111"}}"#,
        )
        .unwrap();
        let t3 = RvaTable::load_from_candidates(&cands);
        assert_eq!(t3.ped_pool, 0x222);

        // 4. Populate DLL rvas.json -> DLL directory wins first!
        std::fs::write(
            dll_rva_dir.join("rvas.json"),
            r#"{"hooks":{"main_tick_callsite":"0x111"},"globals":{"ped_pool":"0x111"}}"#,
        )
        .unwrap();
        let t4 = RvaTable::load_from_candidates(&cands);
        assert_eq!(t4.ped_pool, 0x111);

        // Verify candidate_paths matches the documented 3-tier order.
        let built = RvaTable::candidate_paths(Some(&dll_dir), Some(&larp_root));
        assert_eq!(built[0], dll_dir.join("GotTwoApplesMP").join("rvas.json"));
        assert_eq!(
            built[1],
            larp_root.join("bin").join("GotTwoApples").join("rvas.json")
        );
        assert_eq!(built[2], PathBuf::from("config").join("rvas.json"));
    }

    #[test]
    fn loads_repo_config_rvas_json() {
        let repo_rvas = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.join("config").join("rvas.json"))
            .expect("workspace root");
        if repo_rvas.is_file() {
            let table = RvaTable::load_from_file(&repo_rvas).expect("load repo rvas.json");
            assert!(table.loaded);
            assert_ne!(table.ped_pool, 0);
            assert_ne!(table.vehicle_pool, 0);
            assert_ne!(table.object_pool, 0);
            assert_ne!(table.fn_get_script_handle_for_entity, 0);
            assert_ne!(table.fn_get_entity_speed_vector, 0);
            assert_ne!(table.fn_set_entity_velocity_h, 0);
            assert_eq!(table.get("ped_pool"), Some(table.ped_pool));
            assert!(table.populated_count() > 100);
        }
    }
}
