# Tide's Trainer: dead and unreachable code

Audit of `menyoo-dx12-src` on 2026-12-08 (read-only, nothing changed). Line numbers are for the files as they were on that date (`src/` last changed 2026-12-08 00:09).

"Dead" here means one of:

1. **Unreferenced**: no other code names it (checked by name across `src/`, `proxy/`, `server/`, `crates/`, `examples/`, repeated until nothing new drops out; test-only uses do not count).
2. **Write-only**: the menu writes a value, but the only code that reads it is itself unreferenced, so changing it does nothing.
3. **Unreachable from the menu**: an `Action`, game command or rvas key that exists but no menu row, hotkey or tick loop ever uses.

Name-based checking is conservative: if two things share a name, both are kept. Real dead code is a little larger than listed.

## Summary

| What | Count | Lines that could go (about) |
|---|---|---|
| Unreferenced functions, statics, structs (section 1) | 44 | 664 |
| Write-only menu values and their menu rows (section 2) | 30 BRIDGE fields, 31 menu rows | 534, plus about 60 for the fields themselves in `LiveBridge` and `sync_bridge` (their `lib.rs` getters are counted in section 1) |
| Actions with a handler but no menu row (section 3) | 8 | 152 + 8 enum lines |
| Game commands (`MainThreadCmd`) nothing sends (section 4) | 16 | 386 |
| rvas.json keys the code parses but never reads (section 5) | 137 | ~410 in `trainer.rs` (struct field + parse line + `populated_count` entry) + 137 entries in each rvas json |
| Assets / folders with nothing in them (section 6) | 2 | 0 code |
| **Total** | | **about 2,200 lines** of 86,768 in `src/` |

Most of the size of this trainer is **not** dead code: it is code that a menu row really reaches but that nobody has confirmed works. That part is sized per feature in RECOMMEND.md.

## 1. Unreferenced functions, statics and structs

Nothing calls or names these.

| Name | Kind | Where | Lines |
|---|---|---|---|
| `scan_live_loadout_catalog` | fn | `src/trainer.rs:7957` | 200 |
| `draw_titlebox_glare_rounded` | fn | `src/render.rs:1620` | 145 |
| `apply_probed_catalogs` | fn | `src/menu.rs:3847` | 38 |
| `read_expression_map_entries` | fn | `src/trainer.rs:5324` | 30 |
| `draw_modern_toggle` | fn | `src/render.rs:1767` | 25 |
| `live_ambient_override` | fn | `src/lib.rs:2147` | 19 |
| `body_skel_diag_stats` | fn | `src/hook.rs:1139` | 16 |
| `run_script_by_name` | fn | `src/scripts.rs:182` | 14 |
| `take_test_rumble_tick` | fn | `src/lib.rs:2132` | 12 |
| `live_input_assists` | fn | `src/lib.rs:2116` | 11 |
| `read_body_morph_axis_ids` | fn | `src/trainer.rs:5138` | 11 |
| `live_kbm_overrides` | fn | `src/lib.rs:2101` | 10 |
| `record_overlay` | fn | `src/gpu.rs:666` | 10 |
| `live_timescale` | fn | `src/lib.rs:2191` | 9 |
| `set_peer_entity_ptrs` | fn | `src/coop.rs:761` | 8 |
| `WARDROBE_SLOT_NAMES` | const | `src/menu.rs:1662` | 8 |
| `USAGE` | const | `server/src/main.rs:12` | 7 |
| `perfmon_override_mode` | fn | `src/lib.rs:2167` | 6 |
| `last_ped_spawn_diag` | fn | `src/hook.rs:1223` | 6 |
| `last_name_scan_diag` | fn | `src/trainer.rs:5665` | 6 |
| `stop_photo_booth` | fn | `src/hook.rs:33748` | 5 |
| `LoadoutCatalogEntry` | struct | `src/trainer.rs:344` | 5 |
| `read_clean_cstr_name` | fn | `src/trainer.rs:5582` | 4 |
| `set_lod_scale` | fn | `src/hook.rs:1193` | 3 |
| `active_lod_scale` | fn | `src/hook.rs:1198` | 3 |
| `ped_expr_map_ptr` | fn | `src/hook.rs:1218` | 3 |
| `never_wanted_clears_count` | fn | `src/hook.rs:1691` | 3 |
| `reveal_full_map_enabled` | fn | `src/hook.rs:3723` | 3 |
| `active_movement_clipset_style` | fn | `src/hook.rs:3728` | 3 |
| `set_probe_input_bits` | fn | `src/hook.rs:4279` | 3 |
| `has_pending_spawn` | fn | `src/hook.rs:4309` | 3 |
| `ped_spawn_success_count` | fn | `src/hook.rs:4441` | 3 |
| `clear_area_deleted_count` | fn | `src/hook.rs:4445` | 3 |
| `set_mouse_look_active` | fn | `src/host_bridge.rs:50` | 3 |
| `take_mouse_look_toggle_request` | fn | `src/lib.rs:2112` | 3 |
| `rumble_disabled` | fn | `src/lib.rs:2128` | 3 |
| `take_capture_request` | fn | `src/lib.rs:2174` | 3 |
| `set_aim_held` | fn | `src/lib.rs:2202` | 3 |
| `is_enabled` | fn | `src/plugins.rs:341` | 3 |
| `write_preview_bmp` | fn | `src/render.rs:5529` | 3 |
| `unlock_builtin_cheats` | fn | `src/trainer.rs:5060` | 3 |
| `log_warn` | fn | `crates/menyoo-plugin-sdk/src/lib.rs:206` | 3 |
| `_keep_path_import` | fn | `src/gpu.rs:494` | 1 |
| `LOG_LEVEL_WARN` | const | `crates/menyoo-plugin-sdk/src/lib.rs:43` | 1 |
| | | **44 items** | **664** |

Also never called, but kept alive by name only through the field it reads: `lib.rs:2186 timescale_engaged` (6 lines).

`log_warn` / `LOG_LEVEL_WARN` are part of the plugin SDK that third-party plugins could call; they only look dead because no plugin in this repo uses them. Keep them if the plugin SDK stays.

## 2. Write-only values: the menu writes, nothing reads

`MenyooState::sync_bridge` (`src/menu.rs:2807`) copies menu values into the shared `BRIDGE` struct (`src/menu.rs:64`). These fields came from upstream menyoo-dx12, where a host renderer and input layer read them (`ambient.rs`, `gameinput.rs`, a QPC hook). Those parts are not in this fork: the only readers are the unreferenced `lib.rs` getters in section 1, and the proxy (`proxy/src/lib.rs`) never calls them.

| BRIDGE fields | Only reader (unreferenced) | Menu rows that write them (all "likely broken" in MENU.md) |
|---|---|---|
| `ambient_override`, `ambient_level_bits`, `ambient_r/g/b_bits`, `ssao_strength_bits`, `ssao_radius_bits`, `ambient_hemi`, `emp_blackout` | `lib.rs:2147 live_ambient_override` | Weather > Mood Presets (9 presets from `LIGHTING_PRESETS`, `menu.rs:1492`), Ambient Brightness, Ambient Sky Tint (whole submenu, `menu.rs:9796`), SSAO Strength / Radius, Hemisphere Bounce, EMP / Blackout, Reset Lighting |
| `timescale_bits`, `timescale_engaged`, `bullet_time_on_aim`, `bullet_time_scale_bits`, `aim_held` | `lib.rs:2191 live_timescale`, `lib.rs:2186 timescale_engaged` | Time > Game Speed, Bullet Time On Aim, Bullet Time Scale, Reset Game Speed; the slow-motion part of Testing > Presets > Golden Hour Mode and Panic Button; the Alt+B quick hotkey (`menu.rs:4736`) |
| `kbm_override`, `mouse_sens_bits`, `mouse_deadzone_bits`, `mouse_invert_y`, `toggle_mouse_look_req` | `lib.rs:2101 live_kbm_overrides`, `lib.rs:2112` | Player > First-Person & Camera > PC Mouse-Look Mode, Mouse Sensitivity, Mouse Deadzone Lift, Invert Mouse Y-Axis |
| `auto_sprint`, `auto_drive`, `rapid_fire`, `rapid_fire_hz` | `lib.rs:2116 live_input_assists` | Auto-Sprint Hold (Camera), Auto-Drive Cruise (Vehicles), Rapid-Fire Trigger and Rapid-Fire Rate (Weapons) |
| `disable_rumble`, `test_rumble_ticks` | `lib.rs:2128`, `lib.rs:2132` | Disable Controller Rumble, Test Controller Rumble |
| `perfmon_mode` | `lib.rs:2167 perfmon_override_mode` | HUD Options > Host PerfMon |
| `capture_requested` | `lib.rs:2174 take_capture_request` | Engine Tools > Capture Frame + Targets (F8) |

Removing all of it (the 31 menu rows, their handlers, the lighting/tint preset tables, the Snow Lab code below and the preview-only vehicle list) is about **534 lines** (estimate script: direct lines 456 + 78 lines of functions only they reach).

Two more rows do nothing for other reasons and are in the same 534:

- **Snow Lab** (Weather, `menu.rs:9715`-`9734`, handlers `menu.rs:16483` and `menu.rs:16507`, `trainer.rs:4981-5057`): docs/KNOWN_ISSUES.md already says the writes show nothing.
- **Preview-only vehicle list** (Vehicle Spawner > "Metro Classics (Launch Game to Scan All)", `menu.rs:8231`, `VEHICLE_CATALOG` at `menu.rs:1775`): shown only before the live scan has run; the handler (`menu.rs:11464`) just shows a "Preview Mode" toast.

## 3. Actions with a handler but no menu row

These `Action` variants have a full handler in `execute` but nothing in `build_items`, any hotkey or any test creates them, so they cannot run.

| Action | Handler | Lines | What it would do |
|---|---|---|---|
| `SnapLivePreview` | `menu.rs:17822` | 57 | Saves a preview PNG of the hovered item |
| `QuirkToggleGeoFence` | `menu.rs:13344` | 21 | Joke "geo-fence" mode |
| `ToggleDecreasePeds` | `menu.rs:13474` | 19 | Lower ped density (World > Ped Density does this) |
| `ToggleDecreaseVehs` | `menu.rs:13493` | 19 | Lower traffic density (World > Traffic Density does this) |
| `ToggleBuiltInCheatFlag` | `menu.rs:11173` | 17 | Toggle one of the game's built-in cheat flags |
| `SetLodScalePreset` | `menu.rs:16472` | 11 | LOD presets (the LOD slider does this) |
| `AdjustWardrobeSlot` | `menu.rs:14231` | 5 | Old per-slot wardrobe stepper (replaced by the category Wardrobe) |
| `GiveAllWeapons` | `menu.rs:12124` | 3 | Give every weapon |
| | | **152** | plus 8 lines in the `Action` enum (`menu.rs:619`) |

## 4. Game commands nothing sends

These `MainThreadCmd` variants (`src/hook.rs:149`) have an arm in `run_cmd_on_main_thread` (`hook.rs:8120`) but neither the menu nor the proxy ever queues them. With the functions only they reach, about **386 lines**.

| Command | Enum line | Arm | Only it reaches |
|---|---|---|---|
| `PhotoBoothStage` | `hook.rs:396` | `hook.rs:8724` | `apply_photobooth_stage` (`hook.rs:15624`, 86 lines; old Photo Studio path, replaced by `step_photo_booth`) |
| `ProbeRefreshDiag` | `hook.rs:398` | `hook.rs:8733` | `refresh_probe_diag` (`hook.rs:10175`, 49) |
| `SetActiveWeaponClip` | `hook.rs:406` | `hook.rs:8755` | `apply_set_active_weapon_clip` (`hook.rs:19360`, 47) |
| `GiveLoadout` | `hook.rs:178` | `hook.rs:8257` | `give_weapon_loadout` (`hook.rs:10789`, 33) |
| `SetPedBodyMorph` | `hook.rs:418` | `hook.rs:8792` | `apply_ped_body_morph` (`hook.rs:9996`, 23), `resolve_ped_expr_map_ptr` (`hook.rs:9958`, 29) |
| `InspectMetaPedItemVariations` | `hook.rs:657` | `hook.rs:9215` | `apply_inspect_metaped_item_variations` (`hook.rs:28246`, 10) |
| `TeleportToWaypointSafe` | `hook.rs:403` | `hook.rs:8746` | `apply_teleport_to_waypoint_safe` (`hook.rs:19279`, 7) |
| `SetVehicleToggleModNative` | `hook.rs:340` | `hook.rs:8576` | `apply_vehicle_toggle_mod_native` (`hook.rs:17367`, 6) |
| `CycleWeather` | `hook.rs:163` | `hook.rs:8186` | |
| `PedReplenishSilent` | `hook.rs:151` | `hook.rs:8130` | |
| `WantedUp`, `WantedDown` | `hook.rs:160`, `161` | `hook.rs:8169`, `8176` | |
| `SetVehiclePrimaryRgbNative` | `hook.rs:379` | `hook.rs:8676` | |
| `StatSetInt`, `StatSetFloat`, `StatSetU32` | `hook.rs:486`, `490`, `498` | `hook.rs:8932`-`8941` | |

## 5. rvas.json keys nothing reads

The installed `G:\GTA 6 Xbox\LarpCity\bin\TidesTrainer\rvas.json` (schema 28) has 932 keys and every key the code parses is present. Only three are 0:

| Key | Section | Read by code? | Effect |
|---|---|---|---|
| `wake_physics` | functions | No (only listed in `populated_count`) | None; the key is dead anyway |
| `metaped_bag_body_backpack_m` | globals | Yes, `hook.rs:31041` (Equip Functional Bag) | The male backpack variant of "Equip Bag" likely fails |
| `pool_storage` | offsets | Yes, many pool reads | None: it is an offset and 0 is its real value |

137 of the 911 parsed keys are never read by any code. Each one costs a struct field in `RvaTable` (`trainer.rs:938`), a `parse_json_hex` line in `RvaTable::load` (`trainer.rs:1914`), an entry in `populated_count` (`trainer.rs:3220`) and a line in both `config/rvas.example.json` and the installed rvas.json. That is about **410 lines of Rust** and 274 lines of JSON.

They fall into groups, which shows what was planned and dropped:

- **Audio / speech (12)**: `get_ped_audio_entity`, `get_ped_speech_audio_entity`, `audio_play_pain`, `audio_play_ped_speech_hash`, `audio_stop_ped_speech_hash`, `audio_play_pain_id`, `audio_set_ped_flag`, `audio_set_ambient_voice_hash`, `audio_set_mood_or_animal_hash`, `audio_play_sound_hash_on_ped`, `audio_play_speech_at_pos`, `speech_hash_animal`
- **Movement clipsets / locomotion (21)**: `request_clip_set_by_hash`, `rerequest_clip_set_by_hash`, `has_clip_set_loaded_by_hash`, `get_ped_motion_comp`, `set_ped_movement_clipset_direct`, `reset_ped_movement_clipset_owner`, `reset_ped_movement_clipset_full`, `clear_ped_motion_clipset_slot`, `set_ped_clipset_blend`, `is_clipset_valid_for_ped`, `motion_clipset_owner_off`, `motion_blend_clipset_off`, `loco_set_motion_style`, `loco_reset_motion_style`, `loco_find_motion_type`, `loco_get_active_archetype`, `loco_refresh_archetype`, `loco_invalidate`, `clipset_protag_b_move`, `clipset_npc_male_move`, `clipset_npc_female_move`
- **Inventory / duffel bag (9)**: `inv_slot_duffel_bag`, `inv_slot_none_sentinel`, `inv_tag_duffel_bag`, `inv_add_equip_item`, `inv_can_carry_item`, `inv_resolve_duffel_slot`, `inv_equip_slot_direct`, `inv_get_item_equip_slot`, `get_item_info`
- **Stats / fitness / metabolism (13)**: `stat_write_guard_flag`, `stat_id_get_u64`, `stat_map_lookup`, `stat_prefix_sp_global`, `stat_base_level_ups`, `stat_base_level_downs`, `get_fitness_current_level`, `ped_set_metabolism_94`, `ped_set_metabolism_3a8`, `ped_set_metabolism_388_38c`, `ped_get_metab_3a4`, `ped_reset_metab_374`, `set_ped_height_ft_in`
- **Script store / launcher (10)**: `g_script_store`, `g_script_store_gen`, `game_heap_alloc_16`, `scr_gc_register_buf`, `scr_gc_unregister_buf`, `release_script_by_hash`, `start_script_fire_handle`, `script_hash_photomode`, `script_hash_gym`, `script_hash_arcade`
- **Weather / clock (10)**: `weather_intensity_global`, `wind_scale_global`, `weather_cycle_idx`, `weather_cycle_len`, `weather_cycle_table`, `cycle_weather`, `weather_set_now`, `weather_set_override_u32`, `clock_add_time`, `clock_advance_to`
- **Blips / UI / fog of war (9)**: `get_blip_coords`, `does_blip_exist`, `get_primary_blip_handle`, `get_blip_from_entity`, `is_uiapp_active_core`, `close_uiapp_direct`, `ui_game_feed_post`, `fow_set_layer_enabled`, `fow_layer_enabled_off`
- **Look composer / streaming (6)**: `composer_alloc`, `composer_clear`, `composer_add_look`, `composer_read_entry`, `composer_release`, `stream_look_for_model`
- **Everything else (47)**: `cheat_table`, `par_player_tunables_desc`, `par_cam_debug_director_desc`, `thermal_fx_flag`, `entity_flags`, `veh_shader_rgb2`, `veh_shader_neon_rgb`, `player_info_flags`, `wep_clip_ammo`, `wep_inf_ammo_byte`, `update_entity_world`, `cheat_show_feed`, `par_register_structure`, `par_build_structure`, `create_object_no_offset`, `get_object_from_handle`, `set_veh_engine_flag`, `get_ped_variation_comp`, `veh_set_engine_flag_handle`, `task_duck`, `set_water_height_offset`, `set_ped_ai_flee_flags`, `clear_ped_tasks_immediately`, `wake_physics`, `get_ped_attribute_comp`, `veh_apply_variation_handle`, `get_wanted_component`, `rel_max_cap_off`, `rel_min_floor_off`, `temp_entry_score_off`, `temp_entry_lock_off`, `metaped_lookup_variation`, `attach_to_physical_direct`, `veh_create_reason_off`, `ped_create_model_id_off`, `brawling_style_protag_a`, `brawling_style_protag_b`, `brawling_style_ai`, `metaped_cat_bodylowers`, `metaped_cat_bodynipples`, `metaped_cat_bodygenitals`, `metaped_cat_body_lower_f_detail`, `model_info_filed_hash_off`, `veh_door_lock_flags62_off`, `veh_seat_mgr_excl_driver_off`, `wanted_points_for_level`, `wanted_level_for_points`

The installed rvas.json also has a `veh_mod_categories` section (mod slot names). They are read as data by `parse_veh_mod_categories` (`trainer.rs:4261`), so they are not dead.

## 6. Assets and folders

- `assets/` is empty (the AI preview images were deleted on 2026-12-07). Nothing in `src/` refers to it, so the folder can simply go.
- The installed `TidesTrainer\plugins\` holds only README.txt and `[plugins] enabled = false` is set in the installed TidesTrainer.ini, so the whole plugin host (`src/plugins.rs`, 1,409 lines; `crates/menyoo-plugin-sdk`, 1,025; `examples/hello-plugin`, 189) does nothing in the person's setup today. It is reachable code, so it is in RECOMMEND.md, not counted here.

## 7. Universal mode (other DX12 games)

When no rvas.json is found, the main menu switches to a short "Universal DX12 Overlay" menu (the `else` branch at `menu.rs:5749`) and the Session Info screen shows overlay stats. docs/KNOWN_ISSUES.md says the trainer is only set up for LarpCity, so this branch never shows for the person. It is small (about 30 lines of menu code plus `has_trainer` checks); the screens it opens are shared with Testing, so only the branch itself would go.

## How this was produced

Scripts in the worker's scratchpad (not part of the repo) parsed `build_items` (`menu.rs:5723`), `execute` (`menu.rs:11032`), `run_cmd_on_main_thread` (`hook.rs:8120`), `sync_hook_loops` (`menu.rs:3017`), `sync_bridge` (`menu.rs:2807`), `RvaTable::load` (`trainer.rs:1914`) and the installed rvas.json, then followed every name through all workspace `.rs` files. Line estimates add the lines of the code removed directly and of every function that only that code reaches; they are rough, and lower bounds, because shared helpers stay.
