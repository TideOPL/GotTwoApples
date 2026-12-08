# Tide's Trainer: menu audit

Generated 2026-12-08 from `menyoo-dx12-src` (menu.rs 19,144 lines, hook.rs 34,324 lines) and the installed `G:\GTA 6 Xbox\LarpCity\bin\TidesTrainer\rvas.json` (schema 28, 932 keys). Read-only audit: no code was changed.

## How to read this

- **Order** is what the player sees: Main menu first, then every submenu in the order you reach it. A submenu reachable from two places is listed once, under the first.
- **Code** is the chain `item line → handler line → game side`. `menu.rs:N` is the `items.push(...)` line, the second `menu.rs:N` is the `Action::` arm in `MenyooState::execute` (menu.rs:11032), `hook.rs:N` is the `MainThreadCmd` arm in `run_cmd_on_main_thread` (hook.rs:8120) or the per-tick loop check that does the work.
- **rvas keys**: count of rvas.json keys the handler can reach (through the hook code it calls, up to 6 calls deep, so shared helpers such as the ped pool are included), the first three names, and whether any is missing or 0. The installed rvas.json has every key the code parses; only `wake_physics` and `metaped_bag_body_backpack_m` are 0 (`pool_storage` is an offset and 0 is its real value, so it is left out). So a key problem almost never explains a broken item here; correct-looking keys can still point at the wrong function, which only an in-game test shows.
- **Verdict**: `confirmed-working` = the person confirmed that feature in game (for a whole menu, the row says so); `likely works` = wired end to end (handler → command or tick loop → game call with its keys set) but not confirmed; `likely broken` = code shows it cannot work (writes a value nothing reads, known issue, key 0); `stub` = does nothing in game; `duplicate` = the same thing is already in the menu (the first place is named).
- `(generated)` rows are one template that the code repeats for every catalog entry (every car, weapon, ped, prop...).

## Totals

| Verdict | Rows |
|---|---|
| confirmed-working | 321 |
| likely works | 634 |
| likely broken | 31 |
| stub | 1 |
| duplicate | 120 |
| **all rows (not counting section headers)** | **1107** |

Rows include read-only info lines and submenu links. Universal mode (the overlay on a game with no rvas.json) shows a different, 7-row main menu; it is listed under Main menu after the 12 trainer rows.

## Main menu
`SubmenuId::MainMenu`, built at `src/menu.rs:5730`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Player | menu | menu.rs:5732 | - | likely works | Opens submenu `PlayerOptions` (listed below). |
| Vehicles | menu | menu.rs:5733 | - | likely works | Opens submenu `VehicleOptions` (listed below). |
| Teleport | menu | menu.rs:5734 | - | confirmed-working | Opens the teleport menu (`TeleportOptions`), which the person confirmed works. |
| Weapons | menu | menu.rs:5735 | - | confirmed-working | Opens the weapons menu (`WeaponOptions`), which the person confirmed works. |
| Inventory (…) | menu | menu.rs:5736 | - | confirmed-working | Opens the inventory menu (`InventoryItems`), which the person confirmed works. |
| Weather | menu | menu.rs:5742 | - | confirmed-working | Opens the weather menu (`WeatherLighting`), which the person confirmed works. |
| Time | menu | menu.rs:5743 | - | confirmed-working | Opens the time menu (`TimeOptions`), which the person confirmed works. |
| World | menu | menu.rs:5744 | - | likely works | Opens submenu `MiscOptions` (listed below). |
| Object Spooner | menu | menu.rs:5745 | - | confirmed-working | Opens the Object Spooner menu (`ObjectSpooner`), which the person confirmed works. |
| Fun & Chaos | menu | menu.rs:5746 | - | confirmed-working | Opens the fun modes menu (`FunChaos`), which the person confirmed works. |
| Testing | menu | menu.rs:5747 | - | likely works | Opens submenu `Testing` (listed below). |
| Settings | menu | menu.rs:5748 | - | likely works | Opens submenu `Settings` (listed below). |
| Vision Hax (GPU Shaders) | menu | menu.rs:5750 | - | likely works | Universal mode only (main menu shown when no rvas.json is loaded). Opens `VisionHax`, listed under its trainer-mode place. Description promises 16 HLSL filters; `VISION_PRESETS` (`menu.rs:1567`) has 9 (incl. "None"). |
| HUD & Crosshair Options | menu | menu.rs:5751 | - | likely works | Universal mode only (main menu shown when no rvas.json is loaded). Opens `HudOptions`, listed under its trainer-mode place. |
| Memory Scanner | menu | menu.rs:5752 | - | likely works | Universal mode only (main menu shown when no rvas.json is loaded). Opens `MemoryScanner`, listed under its trainer-mode place. |
| DX12 Tools & Frame Cap | menu | menu.rs:5753 | - | likely works | Universal mode only (main menu shown when no rvas.json is loaded). Opens `EngineTools`, listed under its trainer-mode place. |
| (generated) p_lbl | menu | menu.rs:5760 | - | likely works | Universal mode only (main menu shown when no rvas.json is loaded). Opens `Plugins`, listed under its trainer-mode place. |
| Settings & Themes | menu | menu.rs:5761 | - | likely works | Universal mode only (main menu shown when no rvas.json is loaded). Opens `Settings`, listed under its trainer-mode place. |
| Session & Game Info | menu | menu.rs:5762 | - | likely works | Universal mode only (main menu shown when no rvas.json is loaded). Opens `Players`, listed under its trainer-mode place. |

## Player
`SubmenuId::PlayerOptions`, built at `src/menu.rs:5798`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Skin / Model Changer | menu | menu.rs:5799 | - | confirmed-working | Opens the skin changer menu (`PlayerModelChanger`), which the person confirmed works. |
| Play As Animals | menu | menu.rs:5800 | - | confirmed-working | Opens the play as animals menu (`PlayAsAnimals`), which the person confirmed works. |
| Body, Nutrition & Profiles | menu | menu.rs:5801 | - | likely works | Opens submenu `BodyProfiles` (listed below). |
| Body, Fat & Muscle | menu | menu.rs:5802 | - | confirmed-working | Opens the body menu (`PlayerBodyPhysique`), which the person confirmed works. |
| Wardrobe | menu | menu.rs:5803 | - | confirmed-working | Opens the wardrobe menu (`Wardrobe`), which the person confirmed works. |
| Inventory & Consumables (…) | menu | menu.rs:5804 | - | duplicate | Second way into a submenu already reachable from Main menu > "Inventory ({})" (menu.rs:5736). |
| Survival & Cores | menu | menu.rs:5810 | - | likely works | Opens submenu `SurvivalCores` (listed below). |
| Cash / Wallet & Bank | menu | menu.rs:5811 | - | confirmed-working | Opens the cash menu (`CashEditor`), which the person confirmed works. |
| Animations, Stances & Carry | menu | menu.rs:5812 | - | likely works | Opens submenu `PlayerAnimations` (listed below). |
| First-Person & Camera | menu | menu.rs:5813 | - | likely works | Opens submenu `PlayerControls` (listed below). |
| Damage Proofs | menu | menu.rs:5814 | - | likely works | Opens submenu `PlayerProofs` (listed below). |
| Peds, Pets & Bodyguards | menu | menu.rs:5815 | - | likely works | Opens submenu `PedSpawner` (listed below). |
| *Main-Thread Cheats* | section | menu.rs:5816 | | | |
| Replenish Player | action | menu.rs:5817 → menu.rs:11040 → hook.rs:8122 `ReplenishAndRepair` | 1: `cheat_replenish_and_repair`; all set | likely works | Wired: sends `ReplenishAndRepair`. Not confirmed in game. |
| Max All Player Stats | action | menu.rs:5818 → menu.rs:14226 → hook.rs:8622 `MaxAllPlayerStats` | 16: `get_ped_config_flags_comp`, `get_ped_cores_comp`, `get_ped_metabolism_comp` +13; all set | likely works | Wired: sends `MaxAllPlayerStats`. Not confirmed in game. |
| Invincibility (God Mode) | toggle | menu.rs:5819 → menu.rs:11047 → hook.rs:8148 `SetPlayerGodMode` → tick hook.rs:6586 `LOOP_PLAYER_GOD` | 8: `get_damage_proof_comp`, `get_or_create_damage_proof_comp`, `ped_replenish_armor` +5; all set | confirmed-working | Person confirmed god mode works in game. |
| Infinite Stamina | toggle | menu.rs:5820 → menu.rs:11210 → tick hook.rs:6628 `LOOP_INF_STAMINA` | 5: `get_ped_stamina_comp`, `ped_replenish_silent`, `ped_replenish_stamina` +2; all set | confirmed-working | Person confirmed stamina works in game. |
| Never Wanted | toggle | menu.rs:5821 → menu.rs:11141 → hook.rs:9107 `ClearWantedIfActive` → tick hook.rs:6589 `LOOP_NEVER_WANTED` | 10: `get_ped_net_player`, `get_wanted_comp_ex`, `set_max_wanted_level` +7; all set | confirmed-working | Person confirmed wanted works in game. |
| Wanted Level (6-Star Scale) | slider | menu.rs:5822 → menu.rs:11160 → hook.rs:8183 `SetWantedLevel` → tick hook.rs:6589 `LOOP_NEVER_WANTED` | 10: `get_ped_net_player`, `get_wanted_comp_ex`, `set_max_wanted_level` +7; all set | confirmed-working | Person confirmed wanted works in game. |
| Wipe All Crime Heat & ID | action | menu.rs:5823 → menu.rs:14156 → hook.rs:8604 `WipeAllCrimeHeat` | 32: `current_vehicle`, `clear_bounty_global`, `get_ped_config_flags_comp` +28; all set | likely works | Wired: sends `WipeAllCrimeHeat`. Not confirmed in game. |
| First-Person Mode | toggle | menu.rs:5824 → menu.rs:17968 → tick hook.rs:4766 `LOOP_EX_DETACHED_CAM` | set in shared tick code after the loop check | likely works | Wired: turns on tick loop `LOOP_EX_DETACHED_CAM`. Not confirmed in game. |
| FreeCam | toggle | menu.rs:5825 → menu.rs:18021 → hook.rs:8158 `SetEntityFrozen` → tick hook.rs:4766 `LOOP_EX_DETACHED_CAM` | 4: `current_vehicle`, `phys_freeze`, `phys_unfreeze` +1; all set | confirmed-working | Person confirmed FreeCam works in game. |
| No-Clip | toggle | menu.rs:5826 → menu.rs:11397 → hook.rs:8158 `SetEntityFrozen` → tick hook.rs:4766 `LOOP_EX_DETACHED_CAM` | 4: `current_vehicle`, `phys_freeze`, `phys_unfreeze` +1; all set | likely works | Wired: sends `SetEntityFrozen`; turns on tick loop `LOOP_EX_DETACHED_CAM`. Not confirmed in game. |
| Fly Speed | slider | menu.rs:5827 → menu.rs:11417 | none (menu value only) | confirmed-working | Person confirmed FreeCam works in game. |
| FreeCam Keys | menu | menu.rs:5828 | - | likely works | Opens submenu `SettingsFreeCamBinds` (listed below). |
| *Superpowers & Scale* | section | menu.rs:5829 | | | |
| Orbital Strike At Crosshair | action | menu.rs:5830 → menu.rs:18117 → hook.rs:8763 `OrbitalStrikeAtCrosshair` | 16: `cam_mat_base`, `current_vehicle`, `add_explosion` +12; all set | likely works | Wired: sends `OrbitalStrikeAtCrosshair`. Not confirmed in game. |
| Hulk Ground Slam Now | action | menu.rs:5831 → menu.rs:18091 → hook.rs:8761 `HulkGroundSlam` | 18: `current_vehicle`, `entity_ph_inst`, `add_explosion` +14; all set | likely works | Wired: sends `HulkGroundSlam`. Not confirmed in game. |
| Hulk Slam Hotkey (Space+E / LB+X) | toggle | menu.rs:5832 → menu.rs:18095 → tick hook.rs:7559 `LOOP_EX_HULK_SLAM` | 18: `current_vehicle`, `entity_ph_inst`, `add_explosion` +14; all set | likely works | Wired: turns on tick loop `LOOP_EX_HULK_SLAM`. Not confirmed in game. |
| Grapple / Web Pull (Hold G / LB+RB) | toggle | menu.rs:5833 → menu.rs:18106 → tick hook.rs:7568 `LOOP_EX_GRAPPLE_PULL` | 15: `cam_mat_base`, `current_vehicle`, `entity_ph_inst` +12; all set | likely works | Wired: turns on tick loop `LOOP_EX_GRAPPLE_PULL`. Not confirmed in game. |
| Breathe Fire (Hold F / RB) | toggle | menu.rs:5834 → menu.rs:14172 → tick hook.rs:19868 `LOOP_EX_BREATHE_FIRE` | 9: `cam_mat_base`, `add_explosion`, `add_explosion_native` +6; all set | likely works | Wired: turns on tick loop `LOOP_EX_BREATHE_FIRE`. Not confirmed in game. |
| Ghost Rider Mode | toggle | menu.rs:5835 → menu.rs:14177 → tick hook.rs:19886 `LOOP_EX_GHOST_RIDER` | 9: `current_vehicle`, `add_explosion`, `add_explosion_native` +6; all set | likely works | Wired: turns on tick loop `LOOP_EX_GHOST_RIDER`. Not confirmed in game. |
| Player Forcefield Aura | toggle | menu.rs:5836 → menu.rs:14182 → tick hook.rs:19910 `LOOP_EX_FORCEFIELD` | 15: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +11; all set | likely works | Wired: turns on tick loop `LOOP_EX_FORCEFIELD`. Not confirmed in game. |
| PTFX Hand Flame Trails | toggle | menu.rs:5837 → menu.rs:14221 → tick hook.rs:20093 `LOOP_EX_PTFX_HAND_FLAME` | 8: `add_explosion`, `add_explosion_native`, `expl_substruct_ctor` +5; all set | likely works | Wired: turns on tick loop `LOOP_EX_PTFX_HAND_FLAME`. Not confirmed in game. |
| Player Scale (Tiny..Giant) | slider | menu.rs:5838 → menu.rs:14187 → hook.rs:8613 `SetPlayerScale` | 5: `local_player_ped`, `ped_forward_vec`, `ped_pos_packed` +2; all set | likely works | Wired: sends `SetPlayerScale`. Not confirmed in game. |
| Player Opacity (Alpha) | slider | menu.rs:5839 → menu.rs:14192 → hook.rs:8610 `SetPlayerAlpha` | 3: `reset_entity_alpha`, `set_entity_alpha`, `local_player_ped`; all set | likely works | Wired: sends `SetPlayerAlpha`. Not confirmed in game. |
| Ignite Self (Flame Burst) | action | menu.rs:5840 → menu.rs:14196 → hook.rs:8616 `IgniteSelfOrNearby` | 13: `add_explosion`, `add_explosion_native`, `expl_substruct_ctor` +9; all set | likely works | Wired: sends `IgniteSelfOrNearby`. Not confirmed in game. |
| Ignite Nearby Enemies | action | menu.rs:5841 → menu.rs:14196 → hook.rs:8616 `IgniteSelfOrNearby` | 13: `add_explosion`, `add_explosion_native`, `expl_substruct_ctor` +9; all set | likely works | Wired: sends `IgniteSelfOrNearby`. Not confirmed in game. |
| Sky-Launch + Parachute (+180m) | action | menu.rs:5842 → menu.rs:14201 → hook.rs:8619 `SkyLaunchParachute` | 12: `entity_ph_inst`, `entity_type`, `commit_phys_sync` +9; all set | likely works | Wired: sends `SkyLaunchParachute`. Not confirmed in game. |
| Parachute Glide Mode | toggle | menu.rs:5843 → menu.rs:14206 → tick hook.rs:19934 `LOOP_EX_PARACHUTE_GLIDE` | 10: `cam_mat_base`, `current_vehicle`, `entity_ph_inst` +7; all set | likely works | Wired: turns on tick loop `LOOP_EX_PARACHUTE_GLIDE`. Not confirmed in game. |
| Scuba / Deep Dive Mode | toggle | menu.rs:5844 → menu.rs:14211 → tick hook.rs:19948 `LOOP_EX_SCUBA_DIVE` | 15: `cam_mat_base`, `entity_ph_inst`, `get_ped_config_flags_comp` +12; all set | likely works | Wired: turns on tick loop `LOOP_EX_SCUBA_DIVE`. Not confirmed in game. |
| *Abilities, Wardrobe & Physics* | section | menu.rs:5845 | | | |
| Super Run (Shift+W / LS+A) | toggle | menu.rs:5846 → menu.rs:11111 → tick hook.rs:6447 `LOOP_SUPER_RUN` | 13: `current_vehicle`, `entity_ph_inst`, `entity_type` +10; all set | likely works | Wired: turns on tick loop `LOOP_SUPER_RUN`. Not confirmed in game. |
| Super Jump | toggle | menu.rs:5847 → menu.rs:11126 → tick hook.rs:6430 `LOOP_SUPER_JUMP` | set in shared tick code after the loop check | likely works | Wired: turns on tick loop `LOOP_SUPER_JUMP`. Not confirmed in game. |
| No Ragdoll | toggle | menu.rs:5848 → menu.rs:11079 → hook.rs:8157 `SetPedNoRagdoll` → tick hook.rs:6601 `LOOP_NO_RAGDOLL` | 3: `get_ped_ragdoll_comp`, `local_player_ped`, `ped_entity_id`; all set | likely works | Wired: sends `SetPedNoRagdoll`; turns on tick loop `LOOP_NO_RAGDOLL`. Not confirmed in game. |
| Invisibility | toggle | menu.rs:5849 → menu.rs:11063 → hook.rs:8238 `SetPlayerInvisible` → tick hook.rs:6604 `LOOP_INVISIBLE` | 3: `reset_entity_alpha`, `set_entity_alpha`, `local_player_ped`; all set | likely works | Wired: sends `SetPlayerInvisible`; turns on tick loop `LOOP_INVISIBLE`. Not confirmed in game. |
| Seatbelt | toggle | menu.rs:5850 → menu.rs:11095 → hook.rs:8239 `SetSeatbelt` → tick hook.rs:6607 `LOOP_SEATBELT` | 7: `current_vehicle`, `get_ped_config_flags_comp`, `get_ped_ragdoll_comp` +4; all set | likely works | Wired: sends `SetSeatbelt`; turns on tick loop `LOOP_SEATBELT`. Not confirmed in game. |
| Ignored By Everyone | toggle | menu.rs:5851 → menu.rs:11378 → hook.rs:8243 `SetIgnoredByAll` → tick hook.rs:6610 `LOOP_IGNORED_BY_ALL` | 15: `get_net_player`, `get_ped_config_flags_comp`, `get_ped_net_player` +11; all set | likely works | Wired: sends `SetIgnoredByAll`; turns on tick loop `LOOP_IGNORED_BY_ALL`. Not confirmed in game. |
| Auto-Clean | toggle | menu.rs:5852 → menu.rs:11373 → tick hook.rs:6595 `LOOP_AUTO_CLEAN` | 694: `add_item_reason`, `animal_speech_comp_hash`, `animal_vocal_attack` +689; **0 in rvas.json: `metaped_bag_body_backpack_m`** | likely works | Wired: turns on tick loop `LOOP_AUTO_CLEAN`. Not confirmed in game. |
| Randomize Wardrobe | action | menu.rs:5853 → menu.rs:11226 → hook.rs:8342 `RandomizePlayerWardrobe` | 16: `apply_metaped_outfit_direct`, `check_ped_has_metaped`, `get_ped_metaped_comp` +12; all set | likely works | Wired: sends `RandomizePlayerWardrobe`. Not confirmed in game. |
| Skyfall Launch (+26 m/s) | action | menu.rs:5854 → menu.rs:11221 → hook.rs:8341 `ForcePlayerSkyfall` | 13: `entity_ph_inst`, `entity_type`, `commit_phys_sync` +10; all set | likely works | Wired: sends `ForcePlayerSkyfall`. Not confirmed in game. |
| Clone Player (Defender Twin) | action | menu.rs:5855 → menu.rs:13839 → hook.rs:8376 `ClonePlayerPed` | 101: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +97; all set | likely works | Wired: sends `ClonePlayerPed`. Not confirmed in game. |
| Clone Player (Evil Attacker) | action | menu.rs:5856 → menu.rs:13839 → hook.rs:8376 `ClonePlayerPed` | 101: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +97; all set | likely works | Wired: sends `ClonePlayerPed`. Not confirmed in game. |
| Force Ragdoll / Trip | action | menu.rs:5857 → menu.rs:13886 → hook.rs:8392 `ForcePlayerRagdoll` | 12: `get_ped_ragdoll_comp`, `get_script_handle_for_entity`, `give_ped_nm_message` +8; all set | likely works | Wired: sends `ForcePlayerRagdoll`. Not confirmed in game. |
| Use Nearest World Scenario | action | menu.rs:5858 → menu.rs:14019 → hook.rs:8560 `UseNearestScenario` | 7: `get_script_handle_for_entity`, `task_use_nearest_scenario_to_pos`, `local_player_ped` +4; all set | likely works | Wired: sends `UseNearestScenario`. Not confirmed in game. |
| Drunk Mode (Stagger Sway) | toggle | menu.rs:5859 → menu.rs:14024 → tick hook.rs:6480 `LOOP_DRUNK_MODE` | 9: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +6; all set | likely works | Wired: turns on tick loop `LOOP_DRUNK_MODE`. Not confirmed in game. |
| Super Swim + Inf Breath | toggle | menu.rs:5860 → menu.rs:14029 → tick hook.rs:6483 `LOOP_SUPER_SWIM` | 10: `cam_mat_base`, `current_vehicle`, `entity_ph_inst` +7; all set | likely works | Wired: turns on tick loop `LOOP_SUPER_SWIM`. Not confirmed in game. |
| Clear Player Tasks (Unstick) | action | menu.rs:5861 → menu.rs:13891 → hook.rs:8393 `ClearPlayerTasks` | 5: `clear_ped_secondary_task`, `clear_ped_tasks`, `clear_ped_tasks_both` +2; all set | likely works | Wired: sends `ClearPlayerTasks`. Not confirmed in game. |
| Fix / Re-Enable World Prompts | action | menu.rs:5862 → menu.rs:12912 → hook.rs:9110 `FixWorldPrompts` → tick hook.rs:7350 `LOOP_EX_DISABLE_NPCS` | 42: `clock_pause_flag`, `current_vehicle`, `activate_protag_interactions` +38; all set | likely works | Wired: sends `FixWorldPrompts`; turns on tick loop `LOOP_EX_DISABLE_NPCS`. Not confirmed in game. |

### Player > Skin / Model Changer
`SubmenuId::PlayerModelChanger`, built at `src/menu.rs:6386`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Active Player Skin* | section | menu.rs:6390 | | | |
| Active Skin | info | menu.rs:6391 | - | likely works | Read-only status line (no action). |
| Wear Appearance Mode (Keep Protag Rig) | toggle | menu.rs:6392 → menu.rs:17594 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Appearance Outfit Variant | slider | menu.rs:6400 → menu.rs:17612 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Appearance Swap Status | info | menu.rs:6415 | - | likely works | Read-only status line (no action). |
| Revert Character Appearance | action | menu.rs:6422 → menu.rs:17617 → hook.rs:9325 `RevertCharacterAppearance` | 16: `entity_model_info_off`, `check_ped_has_metaped`, `dress_existing_ped` +13; all set | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Keep Weapons on Model Change | toggle | menu.rs:6430 → menu.rs:17360 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Permanent Skin Override (Cutscenes) | toggle | menu.rs:6437 → menu.rs:14577 → hook.rs:8875 `SetPermanentSkin` → tick hook.rs:7403 `LOOP_EX_PERMANENT_SKIN` | 106: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +102; all set | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Lock Current Skin Permanently | action | menu.rs:6444 → menu.rs:14606 → hook.rs:8875 `SetPermanentSkin` → tick hook.rs:7403 `LOOP_EX_PERMANENT_SKIN` | 106: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +102; all set | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Clear Permanent Skin & Restore | action | menu.rs:6451 → menu.rs:14629 → hook.rs:8882 `ClearPermanentSkinAndRestore` → tick hook.rs:7403 `LOOP_EX_PERMANENT_SKIN` | 106: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +102; all set | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Restore Original Character | action | menu.rs:6459 → menu.rs:16303 → hook.rs:8882 `ClearPermanentSkinAndRestore` → tick hook.rs:7403 `LOOP_EX_PERMANENT_SKIN` | 106: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +102; all set | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Current Skin Outfits & Clothing | menu | menu.rs:6466 | - | confirmed-working | Opens the wardrobe menu (`WardrobeOutfits`), which the person confirmed works. |
| *Transformed Attack, Voices & Walk Style* | section | menu.rs:6474 | | | |
| Attack / Bite Nearest Target | action | menu.rs:6475 → menu.rs:17543 → hook.rs:9283 `TriggerTransformedMeleeAttack` | 72: `add_item_reason`, `animal_speech_comp_hash`, `animal_vocal_attack` +68; all set | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Auto-Bind Attack Key (NPC/Animal) | toggle | menu.rs:6481 → menu.rs:17546 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Speak / Bark / Roar Now | action | menu.rs:6488 → menu.rs:17629 → hook.rs:9286 `PedVocalize` | 51: `animal_speech_comp_hash`, `animal_vocal_attack`, `animal_vocal_bark` +48; all set | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Voice Line Style | slider | menu.rs:6494 → menu.rs:17635 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Vocalization / Pain Type | slider | menu.rs:6501 → menu.rs:17641 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Movement Animation Style | slider | menu.rs:6508 → menu.rs:17710 → hook.rs:9313 `SetMovementClipSetStyle` | 15: `get_ped_loco_comp`, `loco_has_motion_type`, `reset_ped_movement_style` +12; all set | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| *Browse & Swap Playable Skins* | section | menu.rs:6515 | | | |
| (generated) search_lbl | action | menu.rs:6521 → menu.rs:11037 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Clear Skin Search | action | menu.rs:6523 → menu.rs:16331 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Category Filter | slider | menu.rs:6525 → menu.rs:16325 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| (generated) scan_lbl | action | menu.rs:6531 → menu.rs:11318 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| Become Skin by Hash / Name... | action | menu.rs:6532 → menu.rs:11037 | none (menu value only) | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| *(generated) header* | section | menu.rs:6545 | | | |
| (generated) row_label | action | menu.rs:6566 → menu.rs:16258 → hook.rs:9319 `ApplyCharacterAppearance` | 132: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +128; all set | confirmed-working | In the skin changer menu the person confirmed works; this exact row was not singled out. |
| No Skins Match Filter | info | menu.rs:6574 | - | likely works | Read-only status line (no action). |

### Player > Skin / Model Changer > Current Skin Outfits & Clothing
`SubmenuId::WardrobeOutfits`, built at `src/menu.rs:6086`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Cross-Ped Parts, Hair & Shirts* | section | menu.rs:6096 | | | |
| Clothing Part Saver & Transfer | menu | menu.rs:6097 | - | likely works | Opens submenu `WardrobePartTransfer` (listed below). |
| Clothing, Hair & Accessories (…) | menu | menu.rs:6103 | - | likely works | Opens submenu `WardrobeItemsBrowser` (listed below). |
| Tattoo Studio (… Tattoos) | menu | menu.rs:6109 | - | likely works | Opens submenu `TattooStudio` (listed below). |
| *Backpacks & Functional Carry Bags* | section | menu.rs:6115 | | | |
| (generated) bag_lbl | action | menu.rs:6130 → menu.rs:17646 → hook.rs:9301 `EquipFunctionalBag` | 55: `add_item_reason`, `check_ped_has_metaped`, `get_metaped_type` +50; **0 in rvas.json: `metaped_bag_body_backpack_m`** | likely works | Sends `EquipFunctionalBag`; the male backpack variant uses `metaped_bag_body_backpack_m`, which is 0 in rvas.json, so that one bag likely fails. |
| Remove / Unequip Carry Bag | action | menu.rs:6137 → menu.rs:17668 → hook.rs:9304 `RemoveFunctionalBag` | 31: `add_item_reason`, `check_ped_has_metaped`, `get_metaped_type` +27; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| *Quick Strip & Base Presets* | section | menu.rs:6143 | | | |
| Strip All Clothes (Player) | action | menu.rs:6144 → menu.rs:14252 → hook.rs:8822 `StripPlayerClothes` | 43: `apply_metaped_outfit_direct`, `check_ped_has_metaped`, `get_metaped_type` +39; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Underwear Only Preset (Player) | action | menu.rs:6150 → menu.rs:14263 → hook.rs:8825 `ApplyPlayerUnderwearPreset` | 16: `apply_metaped_outfit_direct`, `check_ped_has_metaped`, `get_ped_metaped_comp` +12; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Restore Default Outfit (Player) | action | menu.rs:6156 → menu.rs:14274 → hook.rs:8830 `RestoreDefaultOutfit` | 16: `default_outfit_hash`, `apply_metaped_outfit_direct`, `check_ped_has_metaped` +12; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Strip Clothes (Nearby World NPCs) | action | menu.rs:6162 → menu.rs:14285 → hook.rs:8835 `StripNearbyNpcsClothes` | 19: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +15; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Continuous Strip World NPCs | toggle | menu.rs:6168 → menu.rs:14296 → tick hook.rs:7386 `LOOP_EX_STRIP_WORLD_NPCS` | 19: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +15; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| *Story Mode Outfits (… Live)* | section | menu.rs:6175 | | | |
| Active Outfit ID | info | menu.rs:6189 | - | likely works | Read-only status line (no action). |
| Apply Outfit by Numeric ID / Hash... | action | menu.rs:6190 → menu.rs:11037 | none (menu value only) | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| (generated) scan_o_lbl | action | menu.rs:6201 → menu.rs:16233 | none (menu value only) | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Gender Filter | slider | menu.rs:6202 → menu.rs:13235 → hook.rs:9136 `RefreshActivePedMetaType` | 4: `get_metaped_type`, `local_player_ped`, `protag_model_hash_0` +1; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| (generated) osearch_lbl | action | menu.rs:6214 → menu.rs:11037 | none (menu value only) | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Clear Outfit Search | action | menu.rs:6221 → menu.rs:16252 | none (menu value only) | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Outfit Numeric ID Stepper | slider | menu.rs:6231 → menu.rs:16244 → hook.rs:8752 `ApplyPedOutfitHandle` | 15: `apply_metaped_outfit_direct`, `check_ped_has_metaped`, `get_ped_metaped_comp` +11; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| *Matched Outfits (… / …)* | section | menu.rs:6241 | | | |
| (generated) row_label | action | menu.rs:6263 → menu.rs:16236 → hook.rs:8752 `ApplyPedOutfitHandle` | 15: `apply_metaped_outfit_direct`, `check_ped_has_metaped`, `get_ped_metaped_comp` +11; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| More Outfits Available | info | menu.rs:6271 | - | likely works | Read-only status line (no action). |
| No Outfits Match Search | info | menu.rs:6279 | - | likely works | Read-only status line (no action). |
| *Variation Randomizer & Texture Variants (W9F+)* | section | menu.rs:6287 | | | |
| Cycle Equipped Outfit Textures (Fix Dark Look) | action | menu.rs:6288 → menu.rs:17060 → hook.rs:9225 `CycleEquippedOutfitVariations` | 27: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +23; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Randomize Equipped Outfit Textures (Bright/Alt) | action | menu.rs:6289 → menu.rs:17073 → hook.rs:9225 `CycleEquippedOutfitVariations` | 27: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +23; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Randomize Outfit (Full Reroll) | action | menu.rs:6290 → menu.rs:11226 → hook.rs:8342 `RandomizePlayerWardrobe` | 16: `apply_metaped_outfit_direct`, `check_ped_has_metaped`, `get_ped_metaped_comp` +12; all set | duplicate | Same action as Player > "Randomize Wardrobe" (menu.rs:5853). |
| Wardrobe Preset Index | slider | menu.rs:6291 → menu.rs:11248 → hook.rs:8475 `SetPedWardrobeSeed` | 16: `apply_metaped_outfit_direct`, `check_ped_has_metaped`, `get_ped_metaped_comp` +12; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Re-Apply Outfit Variation | action | menu.rs:6292 → menu.rs:11252 → hook.rs:8475 `SetPedWardrobeSeed` | 16: `apply_metaped_outfit_direct`, `check_ped_has_metaped`, `get_ped_metaped_comp` +12; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| *Quick Actions & Saved Outfits* | section | menu.rs:6293 | | | |
| Saved Outfits & Body (…) | menu | menu.rs:6294 | - | likely works | Opens submenu `SavedOutfits` (listed below). |
| Save Current Outfit + Body... (.json) | action | menu.rs:6300 → menu.rs:11037 | none (menu value only) | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| *Saved Outfits (…)* | section | menu.rs:6301 | | | |
| No Saved Outfits Yet | info | menu.rs:6303 | - | likely works | Read-only status line (no action). |
| (generated) name | action | menu.rs:6306 → menu.rs:11263 → hook.rs:8752 `ApplyPedOutfitHandle` | 29: `apply_metaped_outfit_direct`, `apply_ped_metaped_exprs`, `check_ped_has_metaped` +25; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |

### Player > Skin / Model Changer > Current Skin Outfits & Clothing > Clothing Part Saver & Transfer
`SubmenuId::WardrobePartTransfer`, built at `src/menu.rs:7355`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Inspect & Copy Clothes* | section | menu.rs:7363 | | | |
| Inspect Current Ped Clothes | action | menu.rs:7364 → menu.rs:14646 → hook.rs:8885 `InspectEquippedMetaPedParts` | 20: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +16; all set | likely works | Wired: sends `InspectEquippedMetaPedParts`. Not confirmed in game. |
| Copy Nearest NPC's Clothes | action | menu.rs:7370 → menu.rs:14646 → hook.rs:8885 `InspectEquippedMetaPedParts` | 20: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +16; all set | likely works | Wired: sends `InspectEquippedMetaPedParts`. Not confirmed in game. |
| Copy All Inspected -> Clipboard | action | menu.rs:7376 → menu.rs:14658 | none (menu value only) | likely works | Wired: calls `hook::inspected_metaped_parts`. Not confirmed in game. |
| Save Clipboard Preset... (.json) | action | menu.rs:7382 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| *Apply Cross-Ped Transfer* | section | menu.rs:7388 | | | |
| Apply Clipboard -> Player (…) | action | menu.rs:7389 → menu.rs:14717 | none (menu value only) | likely works | Wired: calls `hook::enqueue_metaped_item_batch`. Not confirmed in game. |
| Apply Clipboard -> Nearest NPC (…) | action | menu.rs:7395 → menu.rs:14717 | none (menu value only) | likely works | Wired: calls `hook::enqueue_metaped_item_batch`. Not confirmed in game. |
| MetaPed Queue / Applied | info | menu.rs:7401 | - | likely works | Read-only status line (no action). |
| Part Row Click Action | slider | menu.rs:7407 → menu.rs:14681 | none (menu value only) | likely works | Wired: stores a menu value (`part_click_remove_mode`) used by the next action. Not confirmed in game. |
| *Inspected Parts (… / …)* | section | menu.rs:7416 | | | |
| (generated) row | action | menu.rs:7434 → menu.rs:14684 → hook.rs:8898 `RemoveMetaPedCategory` | 19: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +15; all set | likely works | Wired: sends `RemoveMetaPedCategory`. Not confirmed in game. |
| *Saved Part Presets (…)* | section | menu.rs:7443 | | | |
| (generated) row | action | menu.rs:7452 → menu.rs:14746 | none (menu value only) | likely works | Wired: calls `hook::enqueue_metaped_item_batch`. Not confirmed in game. |

### Player > Skin / Model Changer > Current Skin Outfits & Clothing > Clothing, Hair & Accessories
`SubmenuId::WardrobeItemsBrowser`, built at `src/menu.rs:7462`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Clothing, Hair & Accessories Browser* | section | menu.rs:7470 | | | |
| (generated) search_lbl | action | menu.rs:7471 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| Clear Clothing Search | action | menu.rs:7478 → menu.rs:14768 | none (menu value only) | likely works | Wired: stores a menu value (`current_op`) used by the next action. Not confirmed in game. |
| Gender Filter | slider | menu.rs:7485 → menu.rs:13227 → hook.rs:9136 `RefreshActivePedMetaType` | 4: `get_metaped_type`, `local_player_ped`, `protag_model_hash_0` +1; all set | likely works | Wired: sends `RefreshActivePedMetaType`. Not confirmed in game. |
| Hairstyles & Grooming Only | toggle | menu.rs:7492 → menu.rs:13243 | none (menu value only) | likely works | Wired: stores a menu value (`wardrobe_grooming_only`) used by the next action. Not confirmed in game. |
| Stack Mode (Merge Accessories) | toggle | menu.rs:7499 → menu.rs:13251 → hook.rs:9133 `SetMetaPedStackMode` | none (menu value only) | likely works | Wired: sends `SetMetaPedStackMode`. Not confirmed in game. |
| Clothing Slot Filter | slider | menu.rs:7506 → menu.rs:14761 | none (menu value only) | likely works | Wired: stores a menu value (`wardrobe_item_slot_idx`) used by the next action. Not confirmed in game. |
| Last Equipped Texture / Color Variant | slider | menu.rs:7519 → menu.rs:17033 → hook.rs:9218 `EquipMetaPedItemVariant` | 25: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +21; all set | likely works | Wired: sends `EquipMetaPedItemVariant`. Not confirmed in game. |
| Cycle All Equipped Outfit Textures | action | menu.rs:7526 → menu.rs:17060 → hook.rs:9225 `CycleEquippedOutfitVariations` | 27: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +23; all set | duplicate | Same action as Player > Skin / Model Changer > Current Skin Outfits & Clothing > "Cycle Equipped Outfit Textures (Fix Dark Look)" (menu.rs:6288). |
| Randomize All Outfit Textures | action | menu.rs:7532 → menu.rs:17073 → hook.rs:9225 `CycleEquippedOutfitVariations` | 27: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +23; all set | duplicate | Same action as Player > Skin / Model Changer > Current Skin Outfits & Clothing > "Randomize Equipped Outfit Textures (Bright/Alt)" (menu.rs:6289). |
| Equip Target Ped | slider | menu.rs:7538 → menu.rs:14774 | none (menu value only) | likely works | Wired: stores a menu value (`wardrobe_target_npc`) used by the next action. Not confirmed in game. |
| Remove Active Slot (…) | action | menu.rs:7546 → menu.rs:14777 → hook.rs:8898 `RemoveMetaPedCategory` | 19: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +15; all set | likely works | Wired: sends `RemoveMetaPedCategory`. Not confirmed in game. |
| *(generated) header* | section | menu.rs:7560 | | | |
| (generated) row | action | menu.rs:7569 → menu.rs:14796 → hook.rs:8896 `WardrobePreview` | 22: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +18; all set | likely works | Wired: sends `WardrobePreview`. Not confirmed in game. |
| No Items Loaded / Matched | info | menu.rs:7577 | - | likely works | Read-only status line (no action). |

### Player > Skin / Model Changer > Current Skin Outfits & Clothing > Tattoo Studio
`SubmenuId::TattooStudio`, built at `src/menu.rs:6974`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Tattoo Target & Atomic Removal* | section | menu.rs:6981 | | | |
| Target: Nearest Human NPC | toggle | menu.rs:6982 → menu.rs:15853 | none (menu value only) | likely works | Wired: stores a menu value (`tattoo_target_npc`) used by the next action. Not confirmed in game. |
| Remove ALL Tattoos (1-Click Atomic) | action | menu.rs:6989 → menu.rs:15877 → hook.rs:9060 `RemoveAllTattoos` | 18: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +14; all set | likely works | Wired: sends `RemoveAllTattoos`. Not confirmed in game. |
| Remove Current Zone Tattoos (…) | action | menu.rs:6995 → menu.rs:15894 → hook.rs:9060 `RemoveAllTattoos` | 18: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +14; all set | likely works | Wired: sends `RemoveAllTattoos`, `RemoveTattooZone`. Not confirmed in game. |
| Tattoo Session Telemetry | info | menu.rs:7001 | - | likely works | Read-only status line (no action). |
| *Filter & Search* | section | menu.rs:7010 | | | |
| Anatomical Zone Filter | slider | menu.rs:7011 → menu.rs:15838 | none (menu value only) | likely works | Wired: stores a menu value (`tattoo_zone_idx`) used by the next action. Not confirmed in game. |
| (generated) search_lbl | action | menu.rs:7023 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| Clear Tattoo Search | action | menu.rs:7030 → menu.rs:15847 | none (menu value only) | likely works | Wired: stores a menu value (`current_op`) used by the next action. Not confirmed in game. |
| *Tattoo Catalog (… / …)* | section | menu.rs:7037 | | | |
| No Tattoos Loaded | info | menu.rs:7043 | - | likely works | Read-only status line (no action). |
| … […] | action | menu.rs:7052 → menu.rs:15856 → hook.rs:8888 `EquipMetaPedItem` | 17: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +13; all set | likely works | Wired: sends `EquipMetaPedItem`. Not confirmed in game. |
| More Tattoos Available | info | menu.rs:7064 | - | likely works | Read-only status line (no action). |

### Player > Skin / Model Changer > Current Skin Outfits & Clothing > Saved Outfits & Body
`SubmenuId::SavedOutfits`, built at `src/menu.rs:6324`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Save Current Outfit + Body... (.json) | action | menu.rs:6325 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| Delete Mode (Select To Remove) | toggle | menu.rs:6331 → menu.rs:16587 | none (menu value only) | likely works | Wired: stores a menu value (`saved_outfit_delete_mode`) used by the next action. Not confirmed in game. |
| *Saved Outfits (…)* | section | menu.rs:6338 | | | |
| No Saved Outfits Yet | info | menu.rs:6340 | - | likely works | Read-only status line (no action). |
| (generated) label | action | menu.rs:6362 → menu.rs:11263 → hook.rs:8752 `ApplyPedOutfitHandle` | 29: `apply_metaped_outfit_direct`, `apply_ped_metaped_exprs`, `check_ped_has_metaped` +25; all set | likely works | Wired: sends `ApplyPedOutfitHandle`, `EquipMetaPedItem`, `SetGranularBodyMorph`. Not confirmed in game. In Delete Mode the same row runs `DeleteSavedOutfit` instead. |

### Player > Play As Animals
`SubmenuId::PlayAsAnimals`, built at `src/menu.rs:7204`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Animal Controls & Safeguards* | section | menu.rs:7206 | | | |
| Active Animal / Skin | info | menu.rs:7207 | - | likely works | Read-only status line (no action). |
| Restore Original Character | action | menu.rs:7214 → menu.rs:16303 → hook.rs:8882 `ClearPermanentSkinAndRestore` → tick hook.rs:7403 `LOOP_EX_PERMANENT_SKIN` | 106: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +102; all set | duplicate | Same action as Player > Skin / Model Changer > "Restore Original Character" (menu.rs:6459). |
| Random Fur / Scale Variation | action | menu.rs:7221 → menu.rs:14539 → hook.rs:8865 `RandomizePedVariation` | 2: `set_ped_random_variation`, `local_player_ped`; all set | confirmed-working | In the play as animals menu the person confirmed works; this exact row was not singled out. |
| Bite / Charge Nearest Target | action | menu.rs:7227 → menu.rs:17543 → hook.rs:9283 `TriggerTransformedMeleeAttack` | 72: `add_item_reason`, `animal_speech_comp_hash`, `animal_vocal_attack` +68; all set | duplicate | Same action as Player > Skin / Model Changer > "Attack / Bite Nearest Target" (menu.rs:6475). |
| Auto-Bind Attack Key (F / LMB / RT / B) | toggle | menu.rs:7233 → menu.rs:17546 | none (menu value only) | duplicate | Same action as Player > Skin / Model Changer > "Auto-Bind Attack Key (NPC/Animal)" (menu.rs:6481). |
| Bark / Growl / Roar Now | action | menu.rs:7240 → menu.rs:17629 → hook.rs:9286 `PedVocalize` | 51: `animal_speech_comp_hash`, `animal_vocal_attack`, `animal_vocal_bark` +48; all set | duplicate | Same action as Player > Skin / Model Changer > "Speak / Bark / Roar Now" (menu.rs:6488). |
| Vocalization Type (0..13) | slider | menu.rs:7246 → menu.rs:17641 | none (menu value only) | duplicate | Same action as Player > Skin / Model Changer > "Vocalization / Pain Type" (menu.rs:6501). |
| Teleport to Deep Ocean Water | action | menu.rs:7253 → menu.rs:14550 → hook.rs:8237 `Teleport` | 14: `current_vehicle`, `entity_ph_inst`, `entity_type` +11; all set | confirmed-working | In the play as animals menu the person confirmed works; this exact row was not singled out. |
| Animal Jump (Spacebar / A / Cross) | toggle | menu.rs:7259 → menu.rs:17551 | none (menu value only) | confirmed-working | In the play as animals menu the person confirmed works; this exact row was not singled out. |
| Jump Now | action | menu.rs:7266 → menu.rs:17567 → hook.rs:9316 `TriggerAnimalJump` | 13: `current_vehicle`, `entity_ph_inst`, `entity_type` +10; all set | confirmed-working | In the play as animals menu the person confirmed works; this exact row was not singled out. |
| Bird Flight Boost (Spacebar) | toggle | menu.rs:7272 → menu.rs:14562 → tick hook.rs:7550 `LOOP_EX_BIRD_FLIGHT_BOOST` | set in shared tick code after the loop check | confirmed-working | In the play as animals menu the person confirmed works; this exact row was not singled out. |
| *Browse Playable Animals* | section | menu.rs:7279 | | | |
| (generated) search_lbl | action | menu.rs:7285 → menu.rs:11037 | none (menu value only) | confirmed-working | In the play as animals menu the person confirmed works; this exact row was not singled out. |
| Clear Animal Search | action | menu.rs:7292 → menu.rs:14499 | none (menu value only) | confirmed-working | In the play as animals menu the person confirmed works; this exact row was not singled out. |
| (generated) scan_lbl | action | menu.rs:7304 → menu.rs:11318 | none (menu value only) | duplicate | Same action as Player > Skin / Model Changer > "<&scan_lbl>" (menu.rs:6531). |
| *Animals (… / AnimalMode=…)* | section | menu.rs:7311 | | | |
| (generated) row | action | menu.rs:7338 → menu.rs:14505 → hook.rs:8859 `BecomeAnimalSkin` → tick hook.rs:7403 `LOOP_EX_PERMANENT_SKIN` | 106: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +102; all set | confirmed-working | In the play as animals menu the person confirmed works; this exact row was not singled out. |
| No Animals Match Search | info | menu.rs:7346 | - | likely works | Read-only status line (no action). |

### Player > Body, Nutrition & Profiles
`SubmenuId::BodyProfiles`, built at `src/menu.rs:6633`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Engine Stats & Phone Sync* | section | menu.rs:6700 | | | |
| Scan / Refresh Engine Stats (… Found) | action | menu.rs:6701 → menu.rs:14980 → hook.rs:8929 `ScanLiveStats` | 1: `g_stats_interface`; all set | likely works | Wired: sends `ScanLiveStats`. Not confirmed in game. |
| Browse All Engine Stats (…) | menu | menu.rs:6707 | - | likely works | Opens submenu `LiveStatsBrowser` (listed below). |
| Dump All Stats to TSV | action | menu.rs:6713 → menu.rs:14991 → hook.rs:8929 `ScanLiveStats` | 1: `g_stats_interface`; all set | likely works | Wired: sends `ScanLiveStats`. Not confirmed in game. |
| Discovered Stats | info | menu.rs:6719 | - | likely works | Read-only status line (no action). |
| *Phone Body, Morphs & Fitness* | section | menu.rs:6725 | | | |
| Granular Body Morphs (… Sliders) | menu | menu.rs:6726 | - | likely works | Opens submenu `BodyMorphs` (listed below). |
| Body Fat (Skinny..Heavy) | slider | menu.rs:6732 → menu.rs:16337 → hook.rs:8795 `ApplyBodyFatMuscle` | 9: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +6; all set | likely works | Wired: sends `ApplyBodyFatMuscle`. Not confirmed in game. |
| Body Muscle (Lean..Jacked) | slider | menu.rs:6739 → menu.rs:16345 → hook.rs:8795 `ApplyBodyFatMuscle` | 9: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +6; all set | likely works | Wired: sends `ApplyBodyFatMuscle`. Not confirmed in game. |
| Metabolic Rate / Body Weight | slider | menu.rs:6746 → menu.rs:15021 | none (menu value only) | likely works | Wired: stores a menu value (`calorie_balance_mode`) used by the next action. Not confirmed in game. |
| Gym Fat / Weight Level | slider | menu.rs:6753 → menu.rs:15063 → hook.rs:9292 `SetGymFitnessLevels` | 34: `body_morph_count`, `body_morph_table`, `apply_ped_metaped_exprs` +31; all set | likely works | Wired: sends `SetGymFitnessLevels`. Not confirmed in game. |
| Gym Muscle / Strength Level | slider | menu.rs:6760 → menu.rs:15027 → hook.rs:9292 `SetGymFitnessLevels` | 34: `body_morph_count`, `body_morph_table`, `apply_ped_metaped_exprs` +31; all set | likely works | Wired: sends `SetGymFitnessLevels`. Not confirmed in game. |
| Gym Cardio Level | slider | menu.rs:6767 → menu.rs:15041 → hook.rs:9292 `SetGymFitnessLevels` | 34: `body_morph_count`, `body_morph_table`, `apply_ped_metaped_exprs` +31; all set | likely works | Wired: sends `SetGymFitnessLevels`. Not confirmed in game. |
| Gym Focus Level | slider | menu.rs:6774 → menu.rs:15052 → hook.rs:9292 `SetGymFitnessLevels` | 34: `body_morph_count`, `body_morph_table`, `apply_ped_metaped_exprs` +31; all set | likely works | Wired: sends `SetGymFitnessLevels`. Not confirmed in game. |
| Max All Gym Stats (Lv. 5) | action | menu.rs:6781 → menu.rs:15077 → hook.rs:9292 `SetGymFitnessLevels` | 34: `body_morph_count`, `body_morph_table`, `apply_ped_metaped_exprs` +31; all set | likely works | Wired: sends `SetGymFitnessLevels`. Not confirmed in game. |
| Character Height (cm) | slider | menu.rs:6787 → menu.rs:15100 → hook.rs:8950 `ApplyPedHeightCm` | 10: `get_ped_metabolism_comp`, `get_script_handle_for_entity`, `ped_set_scale_metab` +7; all set | likely works | Wired: sends `ApplyPedHeightCm`. Not confirmed in game. |
| Official Body Shape Preset | slider | menu.rs:6794 → menu.rs:15105 | none (menu value only) | likely works | Wired: stores a menu value (`official_body_shape_idx`) used by the next action. Not confirmed in game. |
| Apply Selected Body Shape Preset | action | menu.rs:6801 → menu.rs:15111 → hook.rs:8953 `ApplyOfficialBodyShapePreset` | 9: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +6; all set | likely works | Wired: sends `ApplyOfficialBodyShapePreset`. Not confirmed in game. |
| Sync All Body & Workout Stats Now | action | menu.rs:6807 → menu.rs:15126 | none (menu value only) | likely works | Wired: updates menu state. Not confirmed in game. |
| *Relationship Status* | section | menu.rs:6813 | | | |
| Relationship | info | menu.rs:6814 | - | likely works | Read-only status line (no action). |
| Relationship Status Mode | slider | menu.rs:6820 → menu.rs:15144 | none (menu value only) | likely works | Wired: stores a menu value (`relationship_tier`) used by the next action. Not confirmed in game. |
| Relationship Score Override | slider | menu.rs:6827 → menu.rs:15148 | none (menu value only) | likely works | Wired: stores a menu value (`relationship_score`) used by the next action. Not confirmed in game. |
| Apply Relationship Status Now | action | menu.rs:6834 → menu.rs:15157 → hook.rs:9073 `ApplyRelationshipStatus` | 33: `find_temp_entry_by_key`, `get_active_mission_hash`, `get_local_temp_entry` +30; all set | likely works | Wired: sends `ApplyRelationshipStatus`. Not confirmed in game. |
| Lock Relationship Status (Native) | toggle | menu.rs:6840 → menu.rs:15937 → hook.rs:9085 `SetRelationshipLock` → tick hook.rs:7490 `LOOP_EX_LOCK_RELATIONSHIP` | 33: `find_temp_entry_by_key`, `get_active_mission_hash`, `get_local_temp_entry` +30; all set | likely works | Wired: sends `SetRelationshipLock`; turns on tick loop `LOOP_EX_LOCK_RELATIONSHIP`. Not confirmed in game. |
| *Criminal Profile / Temperament* | section | menu.rs:6847 | | | |
| Criminal Profile | info | menu.rs:6848 | - | likely works | Read-only status line (no action). |
| Profile Target | slider | menu.rs:6854 → menu.rs:15953 | none (menu value only) | likely works | Wired: stores a menu value (`temp_target_idx`) used by the next action. Not confirmed in game. |
| Temperament Preset | slider | menu.rs:6861 → menu.rs:15185 | none (menu value only) | likely works | Wired: stores a menu value (`criminal_tier`) used by the next action. Not confirmed in game. |
| Temperament Raw Score | slider | menu.rs:6868 → menu.rs:15189 | none (menu value only) | likely works | Wired: stores a menu value (`criminal_tier`) used by the next action. Not confirmed in game. |
| Apply Criminal Profile Now | action | menu.rs:6875 → menu.rs:15194 → hook.rs:9088 `ApplyTemperamentProfile` | 26: `find_temp_entry_by_key`, `get_active_mission_hash`, `get_local_temp_entry` +23; all set | likely works | Wired: sends `ApplyTemperamentProfile`. Not confirmed in game. |
| Lock Criminal Profile (Native) | toggle | menu.rs:6881 → menu.rs:15957 → hook.rs:9101 `SetTemperamentLock` → tick hook.rs:7493 `LOOP_EX_LOCK_TEMPERAMENT` | 25: `find_temp_entry_by_key`, `get_active_mission_hash`, `get_local_temp_entry` +22; all set | likely works | Wired: sends `SetTemperamentLock`; turns on tick loop `LOOP_EX_LOCK_TEMPERAMENT`. Not confirmed in game. |
| Refresh Relationship & Profile Readback | action | menu.rs:6888 → menu.rs:15976 → hook.rs:9104 `RefreshWave6Status` | 23: `find_temp_entry_by_key`, `get_active_mission_hash`, `get_local_temp_entry` +20; all set | likely works | Wired: sends `RefreshWave6Status`. Not confirmed in game. |
| Session Ops | info | menu.rs:6894 | - | likely works | Read-only status line (no action). |

### Player > Body, Nutrition & Profiles > Browse All Engine Stats
`SubmenuId::LiveStatsBrowser`, built at `src/menu.rs:7074`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| (generated) search_lbl | action | menu.rs:7084 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| Clear Stat Search | action | menu.rs:7091 → menu.rs:15229 | none (menu value only) | likely works | Wired: stores a menu value (`current_op`) used by the next action. Not confirmed in game. |
| Stat Category Filter | slider | menu.rs:7098 → menu.rs:15222 | none (menu value only) | likely works | Wired: stores a menu value (`current_op`) used by the next action. Not confirmed in game. |
| Edit Increment Step | slider | menu.rs:7105 → menu.rs:15234 | none (menu value only) | likely works | Wired: stores a menu value (`live_stat_step_idx`) used by the next action. Not confirmed in game. |
| Refresh CStatMap | action | menu.rs:7112 → menu.rs:14980 → hook.rs:8929 `ScanLiveStats` | 1: `g_stats_interface`; all set | duplicate | Same action as Player > Body, Nutrition & Profiles > "Scan / Refresh Engine Stats ({} Found)" (menu.rs:6701). |
| Dump Stats to TSV | action | menu.rs:7118 → menu.rs:14991 → hook.rs:8929 `ScanLiveStats` | 1: `g_stats_interface`; all set | duplicate | Same action as Player > Body, Nutrition & Profiles > "Dump All Stats to TSV" (menu.rs:6713). |
| *Stats (… / … Shown)* | section | menu.rs:7127 | | | |
| No Stats Found | info | menu.rs:7131 | - | likely works | Read-only status line (no action). |
| […] … | slider | menu.rs:7144 → menu.rs:15239 → hook.rs:8947 `StatIncFloat` | 11: `stat_id_get_bool`, `stat_id_get_float`, `stat_id_get_int` +8; all set | likely works | Wired: sends `StatIncFloat`, `StatIncInt`, `StatSetBool`. Not confirmed in game. |

### Player > Body, Nutrition & Profiles > Granular Body Morphs
`SubmenuId::BodyMorphs`, built at `src/menu.rs:6902`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Granular Body Proportion Controls* | section | menu.rs:6909 | | | |
| Target: Nearest Human NPC | toggle | menu.rs:6910 → menu.rs:15815 | none (menu value only) | likely works | Wired: stores a menu value (`body_morph_target_npc`) used by the next action. Not confirmed in game. |
| Body Region Filter | slider | menu.rs:6917 → menu.rs:15782 | none (menu value only) | likely works | Wired: stores a menu value (`body_morph_region_idx`) used by the next action. Not confirmed in game. |
| Extended Overdrive Range (-1.5..+2.0) | toggle | menu.rs:6924 → menu.rs:15812 | none (menu value only) | likely works | Wired: stores a menu value (`body_morph_overdrive`) used by the next action. Not confirmed in game. |
| Reset All Body Morphs (0.0) | action | menu.rs:6931 → menu.rs:15818 → hook.rs:9057 `ResetAllGranularBodyMorphs` | 23: `apply_ped_metaped_exprs`, `check_ped_has_metaped`, `get_metaped_type` +19; all set | likely works | Wired: sends `ResetAllGranularBodyMorphs`. Not confirmed in game. |
| Active Morph Overrides | info | menu.rs:6937 | - | likely works | Read-only status line (no action). |
| *Body Morph Sliders (… / …)* | section | menu.rs:6943 | | | |
| No Body Morphs Loaded | info | menu.rs:6949 | - | likely works | Read-only status line (no action). |
| … […] | slider | menu.rs:6959 → menu.rs:15791 → hook.rs:9050 `SetGranularBodyMorph` | 23: `apply_ped_metaped_exprs`, `check_ped_has_metaped`, `get_metaped_type` +19; all set | likely works | Wired: sends `SetGranularBodyMorph`. Not confirmed in game. |

### Player > Body, Fat & Muscle
`SubmenuId::PlayerBodyPhysique`, built at `src/menu.rs:6579`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Fat, Muscle & Height* | section | menu.rs:6580 | | | |
| Body Fat (Skinny..Heavy) | slider | menu.rs:6581 → menu.rs:16337 → hook.rs:8795 `ApplyBodyFatMuscle` | 9: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +6; all set | duplicate | Same action as Player > Body, Nutrition & Profiles > "Body Fat (Skinny..Heavy)" (menu.rs:6732). |
| Body Muscle (Lean..Jacked) | slider | menu.rs:6588 → menu.rs:16345 → hook.rs:8795 `ApplyBodyFatMuscle` | 9: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +6; all set | duplicate | Same action as Player > Body, Nutrition & Profiles > "Body Muscle (Lean..Jacked)" (menu.rs:6739). |
| Body Height / Scale | slider | menu.rs:6595 → menu.rs:16353 → hook.rs:8816 `SetPedPhysiqueScale` | 8: `get_ped_metabolism_comp`, `ped_set_scale_metab`, `local_player_ped` +5; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |
| Lock Fat/Muscle Across Outfits | toggle | menu.rs:6602 → menu.rs:16359 → tick hook.rs:7362 `LOOP_EX_LOCK_PHYSIQUE` | 18: `body_morph_count`, `body_morph_table`, `check_ped_has_metaped` +15; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |
| *Quick Physique Presets* | section | menu.rs:6609 | | | |
| Preset: Skinny / Lean | action | menu.rs:6610 → menu.rs:16374 → hook.rs:8795 `ApplyBodyFatMuscle` | 15: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +12; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |
| Preset: Athletic / Fit | action | menu.rs:6611 → menu.rs:16374 → hook.rs:8795 `ApplyBodyFatMuscle` | 15: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +12; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |
| Preset: Shredded / Ripped | action | menu.rs:6612 → menu.rs:16374 → hook.rs:8795 `ApplyBodyFatMuscle` | 15: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +12; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |
| Preset: Bodybuilder / Jacked | action | menu.rs:6613 → menu.rs:16374 → hook.rs:8795 `ApplyBodyFatMuscle` | 15: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +12; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |
| Preset: Heavy / Max Fat | action | menu.rs:6614 → menu.rs:16374 → hook.rs:8795 `ApplyBodyFatMuscle` | 15: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +12; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |
| Preset: Absolute Unit (Hulk) | action | menu.rs:6615 → menu.rs:16374 → hook.rs:8795 `ApplyBodyFatMuscle` | 15: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +12; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |
| Reset Body to Default | action | menu.rs:6616 → menu.rs:16410 → hook.rs:8801 `ResetBodyMorphs` | 13: `body_morph_count`, `body_morph_table`, `apply_ped_metaped_exprs` +10; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |
| *Engine Body Build Presets (0-15)* | section | menu.rs:6617 | | | |
| Native Body Build Preset | slider | menu.rs:6618 → menu.rs:16396 → hook.rs:8798 `ApplyBodyPresetIdx` | 9: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +6; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |
| Apply Selected Engine Build | action | menu.rs:6625 → menu.rs:16400 → hook.rs:8798 `ApplyBodyPresetIdx` | 9: `body_morph_count`, `body_morph_table`, `get_ped_anim_owner` +6; all set | confirmed-working | In the body menu the person confirmed works; this exact row was not singled out. |

### Player > Wardrobe
`SubmenuId::Wardrobe`, built at `src/menu.rs:6058`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| (generated) cat.label | menu | menu.rs:6062 → menu.rs:14884 → hook.rs:8895 `WardrobeBegin` | 20: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +16; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| Outfits & More | menu | menu.rs:6066 | - | duplicate | Second way into a submenu already reachable from Player > Skin / Model Changer > "Current Skin Outfits & Clothing" (menu.rs:6466). |

### Player > Wardrobe > (one clothing category)
`SubmenuId::WardrobeCategory`, built at `src/menu.rs:6069`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| None | action | menu.rs:6071 → menu.rs:14909 → hook.rs:8897 `WardrobeFinish` | 22: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +18; all set | confirmed-working | In the wardrobe menu the person confirmed works; this exact row was not singled out. |
| (generated) truncate_menu_label(it.name | action | menu.rs:6075 → menu.rs:14796 → hook.rs:8896 `WardrobePreview` | 22: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +18; all set | duplicate | Same action as Player > Skin / Model Changer > Current Skin Outfits & Clothing > Clothing, Hair & Accessories > "<&row>" (menu.rs:7569). |
| Nothing here | info | menu.rs:6082 | - | likely works | Read-only status line (no action). |

### Inventory
`SubmenuId::InventoryItems`, built at `src/menu.rs:5865`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Quick Packs & Controls* | section | menu.rs:5878 | | | |
| Give Buffs & Meds Pack | action | menu.rs:5879 → menu.rs:13131 → hook.rs:9127 `GiveInventoryItem` | 12: `add_item_reason`, `get_ped_inv_alt`, `get_ped_inventory` +9; all set | confirmed-working | In the inventory menu the person confirmed works; this exact row was not singled out. |
| Give Tools & Heist Gear Kit | action | menu.rs:5885 → menu.rs:13173 → hook.rs:9127 `GiveInventoryItem` | 12: `add_item_reason`, `get_ped_inv_alt`, `get_ped_inventory` +9; all set | confirmed-working | In the inventory menu the person confirmed works; this exact row was not singled out. |
| *Backpacks & Functional Carry Bags* | section | menu.rs:5891 | | | |
| (generated) bag_lbl | action | menu.rs:5906 → menu.rs:17646 → hook.rs:9301 `EquipFunctionalBag` | 55: `add_item_reason`, `check_ped_has_metaped`, `get_metaped_type` +50; **0 in rvas.json: `metaped_bag_body_backpack_m`** | duplicate | Same action as Player > Skin / Model Changer > Current Skin Outfits & Clothing > "<bag_lbl>" (menu.rs:6130). |
| Remove / Unequip Carry Bag | action | menu.rs:5913 → menu.rs:17668 → hook.rs:9304 `RemoveFunctionalBag` | 31: `add_item_reason`, `check_ped_has_metaped`, `get_metaped_type` +27; all set | duplicate | Same action as Player > Skin / Model Changer > Current Skin Outfits & Clothing > "Remove / Unequip Carry Bag" (menu.rs:6137). |
| *All Inventory Items* | section | menu.rs:5919 | | | |
| Give All in Category (…, x…) | action | menu.rs:5920 → menu.rs:13201 → hook.rs:9127 `GiveInventoryItem` | 12: `add_item_reason`, `get_ped_inv_alt`, `get_ped_inventory` +9; all set | confirmed-working | In the inventory menu the person confirmed works; this exact row was not singled out. |
| Item Category | slider | menu.rs:5926 → menu.rs:13095 | none (menu value only) | confirmed-working | In the inventory menu the person confirmed works; this exact row was not singled out. |
| Grant Quantity | slider | menu.rs:5933 → menu.rs:13109 | none (menu value only) | confirmed-working | In the inventory menu the person confirmed works; this exact row was not singled out. |
| (generated) search_lbl | action | menu.rs:5940 → menu.rs:11037 | none (menu value only) | confirmed-working | In the inventory menu the person confirmed works; this exact row was not singled out. |
| Clear Inventory Search | action | menu.rs:5947 → menu.rs:13103 | none (menu value only) | confirmed-working | In the inventory menu the person confirmed works; this exact row was not singled out. |
| Inventory Telemetry | info | menu.rs:5954 | - | likely works | Read-only status line (no action). |
| *(generated) header* | section | menu.rs:5967 | | | |
| (generated) row | action | menu.rs:5976 → menu.rs:13115 → hook.rs:9127 `GiveInventoryItem` | 12: `add_item_reason`, `get_ped_inv_alt`, `get_ped_inventory` +9; all set | confirmed-working | In the inventory menu the person confirmed works; this exact row was not singled out. |
| No Inventory Items Matched | info | menu.rs:5984 | - | likely works | Read-only status line (no action). |

### Player > Survival & Cores
`SubmenuId::SurvivalCores`, built at `src/menu.rs:5993`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Sandbox Engine Cores, Stamina & Special* | section | menu.rs:5995 | | | |
| Replenish All Cores & Special | action | menu.rs:5996 → menu.rs:13574 → hook.rs:8491 `ReplenishAllCores` | 12: `get_ped_cores_comp`, `get_ped_metabolism_comp`, `get_ped_special_comp` +9; all set | likely works | Wired: sends `ReplenishAllCores`. Not confirmed in game. |
| Infinite Cores & Special Loop | toggle | menu.rs:5997 → menu.rs:13592 → hook.rs:8491 `ReplenishAllCores` → tick hook.rs:6631 `LOOP_INF_CORES_SPECIAL` | 12: `get_ped_cores_comp`, `get_ped_metabolism_comp`, `get_ped_special_comp` +9; all set | likely works | Wired: sends `ReplenishAllCores`; turns on tick loop `LOOP_INF_CORES_SPECIAL`. Not confirmed in game. |
| Clean Ped Blood & Dirt | action | menu.rs:5998 → menu.rs:13581 → hook.rs:8494 `CleanPedDamage` | 3: `ped_clean_damage`, `local_player_ped`, `ped_entity_id`; all set | likely works | Wired: sends `CleanPedDamage`. Not confirmed in game. |
| Clear Bounty & Regional Heat | action | menu.rs:5999 → menu.rs:13586 → hook.rs:8497 `ClearBountyAndHeat` | 7: `clear_bounty_global`, `get_ped_config_flags_comp`, `set_wanted_level` +4; all set | likely works | Wired: sends `ClearBountyAndHeat`. Not confirmed in game. |
| Wipe All Crime-ID & Vehicle Heat | action | menu.rs:6000 → menu.rs:14156 → hook.rs:8604 `WipeAllCrimeHeat` | 32: `current_vehicle`, `clear_bounty_global`, `get_ped_config_flags_comp` +28; all set | duplicate | Same action as Player > "Wipe All Crime Heat & ID" (menu.rs:5823). |
| Infinite Eagle Eye / Focus | toggle | menu.rs:6001 → menu.rs:14216 → tick hook.rs:19967 `LOOP_EX_EAGLE_EYE` | 12: `get_ped_cores_comp`, `get_ped_metabolism_comp`, `get_ped_special_comp` +9; all set | likely works | Wired: turns on tick loop `LOOP_EX_EAGLE_EYE`. Not confirmed in game. |
| CCTV / Surveillance Shield | toggle | menu.rs:6002 → menu.rs:14162 → hook.rs:8607 `SetCctvStealthShield` | 14: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +10; all set | likely works | Wired: sends `SetCctvStealthShield`. Not confirmed in game. |
| No Open-Carry Civilian Panic | toggle | menu.rs:6003 → menu.rs:14167 → tick hook.rs:7398 `LOOP_EX_NO_OPEN_CARRY_PANIC` | 14: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +10; all set | likely works | Wired: turns on tick loop `LOOP_EX_NO_OPEN_CARRY_PANIC`. Not confirmed in game. |
| *Regional Heat & Combat Flags* | section | menu.rs:6004 | | | |
| Heat Shield (No Witnesses) | toggle | menu.rs:6005 → menu.rs:13600 → hook.rs:8500 `SetPedConfigFlag` → tick hook.rs:6637 `LOOP_NO_WITNESSES` | 14: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +10; all set | likely works | Wired: sends `SetPedConfigFlag`; turns on tick loop `LOOP_NO_WITNESSES`. Not confirmed in game. |
| One-Shot Enemies (PCF 106) | toggle | menu.rs:6006 → menu.rs:13606 → tick hook.rs:6641 `LOOP_ONE_SHOT_NPCS` | 14: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +10; all set | likely works | Wired: turns on tick loop `LOOP_ONE_SHOT_NPCS`. Not confirmed in game. |
| Never Drown / Infinite Breath | toggle | menu.rs:6007 → menu.rs:13611 → hook.rs:8500 `SetPedConfigFlag` → tick hook.rs:6652 `LOOP_NEVER_DROWN` | 5: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +2; all set | likely works | Wired: sends `SetPedConfigFlag`; turns on tick loop `LOOP_NEVER_DROWN`. Not confirmed in game. |
| Bulletproof Inside Vehicles | toggle | menu.rs:6008 → menu.rs:13618 → hook.rs:8500 `SetPedConfigFlag` → tick hook.rs:6658 `LOOP_BULLETPROOF_IN_VEH` | 5: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +2; all set | likely works | Wired: sends `SetPedConfigFlag`; turns on tick loop `LOOP_BULLETPROOF_IN_VEH`. Not confirmed in game. |
| *Sandbox Engine Realism & Ped Flags* | section | menu.rs:6009 | | | |
| Keep Engine On When Exiting | toggle | menu.rs:6010 → menu.rs:13624 → hook.rs:8500 `SetPedConfigFlag` | 5: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +2; all set | likely works | Wired: sends `SetPedConfigFlag`. Not confirmed in game. |
| Disable Auto-Holster | toggle | menu.rs:6011 → menu.rs:13624 → hook.rs:8500 `SetPedConfigFlag` | 5: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +2; all set | likely works | Wired: sends `SetPedConfigFlag`. Not confirmed in game. |
| No Melee Knockout | toggle | menu.rs:6012 → menu.rs:13624 → hook.rs:8500 `SetPedConfigFlag` | 5: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +2; all set | likely works | Wired: sends `SetPedConfigFlag`. Not confirmed in game. |
| Never Lose Hat / Props | toggle | menu.rs:6013 → menu.rs:13624 → hook.rs:8500 `SetPedConfigFlag` | 5: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +2; all set | likely works | Wired: sends `SetPedConfigFlag`. Not confirmed in game. |
| Force Stealth Stance | toggle | menu.rs:6014 → menu.rs:13624 → hook.rs:8500 `SetPedConfigFlag` | 5: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +2; all set | likely works | Wired: sends `SetPedConfigFlag`. Not confirmed in game. |
| Zero-G Floating Ragdoll | toggle | menu.rs:6015 → menu.rs:13624 → hook.rs:8500 `SetPedConfigFlag` | 5: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +2; all set | likely works | Wired: sends `SetPedConfigFlag`. Not confirmed in game. |
| *Component Status* | section | menu.rs:6016 | | | |
| Survival Cores Comp | info | menu.rs:6017 | - | likely works | Read-only status line (no action). |
| Special Ability Comp | info | menu.rs:6018 | - | likely works | Read-only status line (no action). |

### Player > Cash / Wallet & Bank
`SubmenuId::CashEditor`, built at `src/menu.rs:6021`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Story Mode Balances* | section | menu.rs:6036 | | | |
| Pocket Cash | info | menu.rs:6037 | - | likely works | Read-only status line (no action). |
| Wallet Cash | info | menu.rs:6038 | - | likely works | Read-only status line (no action). |
| Bank Account | info | menu.rs:6039 | - | likely works | Read-only status line (no action). |
| Total Net Cash | info | menu.rs:6040 | - | likely works | Read-only status line (no action). |
| Refresh Balances | action | menu.rs:6046 → menu.rs:11244 → hook.rs:8472 `RefreshCashBalances` | 9: `cash_bank_slot`, `cash_pocket_slot`, `cash_wallet_slot` +6; all set | confirmed-working | In the cash menu the person confirmed works; this exact row was not singled out. |
| *Add Story Mode Cash* | section | menu.rs:6047 | | | |
| Add $1,000 Cash | action | menu.rs:6048 → menu.rs:11231 → hook.rs:8469 `AddStoryCash` | 12: `add_item_reason`, `cash_bank_slot`, `cash_pocket_slot` +9; all set | confirmed-working | In the cash menu the person confirmed works; this exact row was not singled out. |
| Add $10,000 Cash | action | menu.rs:6049 → menu.rs:11231 → hook.rs:8469 `AddStoryCash` | 12: `add_item_reason`, `cash_bank_slot`, `cash_pocket_slot` +9; all set | confirmed-working | In the cash menu the person confirmed works; this exact row was not singled out. |
| Add $100,000 Cash | action | menu.rs:6050 → menu.rs:11231 → hook.rs:8469 `AddStoryCash` | 12: `add_item_reason`, `cash_bank_slot`, `cash_pocket_slot` +9; all set | confirmed-working | In the cash menu the person confirmed works; this exact row was not singled out. |
| Add $1,000,000 Cash | action | menu.rs:6051 → menu.rs:11231 → hook.rs:8469 `AddStoryCash` | 12: `add_item_reason`, `cash_bank_slot`, `cash_pocket_slot` +9; all set | confirmed-working | In the cash menu the person confirmed works; this exact row was not singled out. |
| Add $10,000,000 Cash | action | menu.rs:6052 → menu.rs:11231 → hook.rs:8469 `AddStoryCash` | 12: `add_item_reason`, `cash_bank_slot`, `cash_pocket_slot` +9; all set | confirmed-working | In the cash menu the person confirmed works; this exact row was not singled out. |
| *Direct Bank Deposits* | section | menu.rs:6053 | | | |
| Deposit $100,000 to Bank | action | menu.rs:6054 → menu.rs:11231 → hook.rs:8469 `AddStoryCash` | 12: `add_item_reason`, `cash_bank_slot`, `cash_pocket_slot` +9; all set | confirmed-working | In the cash menu the person confirmed works; this exact row was not singled out. |
| Deposit $1,000,000 to Bank | action | menu.rs:6055 → menu.rs:11231 → hook.rs:8469 `AddStoryCash` | 12: `add_item_reason`, `cash_bank_slot`, `cash_pocket_slot` +9; all set | confirmed-working | In the cash menu the person confirmed works; this exact row was not singled out. |

### Player > Animations, Stances & Carry
`SubmenuId::PlayerAnimations`, built at `src/menu.rs:7159`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Full In-Game Animation Player* | section | menu.rs:7161 | | | |
| Animation Player (… Clips) | menu | menu.rs:7162 | - | likely works | Opens submenu `AnimationPlayer` (listed below). |
| Movement Animation Style | slider | menu.rs:7169 → menu.rs:17710 → hook.rs:9313 `SetMovementClipSetStyle` | 15: `get_ped_loco_comp`, `loco_has_motion_type`, `reset_ped_movement_style` +12; all set | duplicate | Same action as Player > Skin / Model Changer > "Movement Animation Style" (menu.rs:6508). |
| Attack / Bite Nearest Target (NPC/Animal) | action | menu.rs:7176 → menu.rs:17543 → hook.rs:9283 `TriggerTransformedMeleeAttack` | 72: `add_item_reason`, `animal_speech_comp_hash`, `animal_vocal_attack` +68; all set | duplicate | Same action as Player > Skin / Model Changer > "Attack / Bite Nearest Target" (menu.rs:6475). |
| Speak / Bark / Roar Now | action | menu.rs:7182 → menu.rs:17629 → hook.rs:9286 `PedVocalize` | 51: `animal_speech_comp_hash`, `animal_vocal_attack`, `animal_vocal_bark` +48; all set | duplicate | Same action as Player > Skin / Model Changer > "Speak / Bark / Roar Now" (menu.rs:6488). |
| *World Scenarios & Emotes* | section | menu.rs:7188 | | | |
| Use Nearest World Scenario | action | menu.rs:7189 → menu.rs:14236 → hook.rs:8628 `PlayerEmoteAction` | 40: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +36; all set | likely works | Wired: sends `PlayerEmoteAction`. Not confirmed in game. |
| Hands Up / Surrender | action | menu.rs:7190 → menu.rs:14236 → hook.rs:8628 `PlayerEmoteAction` | 40: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +36; all set | likely works | Wired: sends `PlayerEmoteAction`. Not confirmed in game. |
| Alert / Guard Stance | action | menu.rs:7191 → menu.rs:14236 → hook.rs:8628 `PlayerEmoteAction` | 40: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +36; all set | likely works | Wired: sends `PlayerEmoteAction`. Not confirmed in game. |
| Crouch Stance | action | menu.rs:7192 → menu.rs:14236 → hook.rs:8628 `PlayerEmoteAction` | 40: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +36; all set | likely works | Wired: sends `PlayerEmoteAction`. Not confirmed in game. |
| Low Stealth Crouch | action | menu.rs:7193 → menu.rs:14236 → hook.rs:8628 `PlayerEmoteAction` | 40: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +36; all set | likely works | Wired: sends `PlayerEmoteAction`. Not confirmed in game. |
| Prone / Low Crawl | action | menu.rs:7194 → menu.rs:14236 → hook.rs:8628 `PlayerEmoteAction` | 40: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +36; all set | likely works | Wired: sends `PlayerEmoteAction`. Not confirmed in game. |
| Cower / Take Cover | action | menu.rs:7195 → menu.rs:14236 → hook.rs:8628 `PlayerEmoteAction` | 40: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +36; all set | likely works | Wired: sends `PlayerEmoteAction`. Not confirmed in game. |
| Play Dead / Ragdoll Drop | action | menu.rs:7196 → menu.rs:14236 → hook.rs:8628 `PlayerEmoteAction` | 40: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +36; all set | likely works | Wired: sends `PlayerEmoteAction`. Not confirmed in game. |
| Clear Tasks / Stand Up | action | menu.rs:7197 → menu.rs:14236 → hook.rs:8628 `PlayerEmoteAction` | 40: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +36; all set | likely works | Wired: sends `PlayerEmoteAction`. Not confirmed in game. |
| *Tactical Ped Actions* | section | menu.rs:7198 | | | |
| Restrain / Handcuff Nearest Ped | action | menu.rs:7199 → menu.rs:15986 → hook.rs:8631 `RestrainNearestPed` | 25: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +21; all set | likely works | Wired: sends `RestrainNearestPed`. Not confirmed in game. |
| Unrestrain / Free Nearest Ped | action | menu.rs:7200 → menu.rs:15991 → hook.rs:8634 `UnrestrainNearestPed` | 22: `check_ped_has_metaped`, `clear_ped_tasks`, `clear_ped_tasks_both` +18; all set | likely works | Wired: sends `UnrestrainNearestPed`. Not confirmed in game. |
| Body Carry Nearest Ped | toggle | menu.rs:7201 → menu.rs:15996 → hook.rs:8637 `ToggleCarryNearestPed` | 11: `phys_unfreeze`, `local_player_ped`, `ped_forward_vec` +7; all set | likely works | Wired: sends `ToggleCarryNearestPed`. Not confirmed in game. |

### Player > Animations, Stances & Carry > Animation Player
`SubmenuId::AnimationPlayer`, built at `src/menu.rs:7586`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Playback Controls* | section | menu.rs:7599 | | | |
| (generated) search_lbl | action | menu.rs:7600 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| Clear Animation Search | action | menu.rs:7607 → menu.rs:14834 | none (menu value only) | likely works | Wired: stores a menu value (`current_op`) used by the next action. Not confirmed in game. |
| Animation Category | slider | menu.rs:7614 → menu.rs:14827 | none (menu value only) | likely works | Wired: stores a menu value (`anim_category_idx`) used by the next action. Not confirmed in game. |
| Loop Animation | toggle | menu.rs:7621 → menu.rs:14840 | none (menu value only) | likely works | Wired: stores a menu value (`anim_looped`) used by the next action. Not confirmed in game. |
| Upper-Body Only (Walk While Animating) | toggle | menu.rs:7628 → menu.rs:14841 | none (menu value only) | likely works | Wired: stores a menu value (`anim_upper_body`) used by the next action. Not confirmed in game. |
| Hold Last Frame | toggle | menu.rs:7635 → menu.rs:14842 | none (menu value only) | likely works | Wired: stores a menu value (`anim_hold_last`) used by the next action. Not confirmed in game. |
| Target Ped | slider | menu.rs:7642 → menu.rs:14843 | none (menu value only) | likely works | Wired: stores a menu value (`anim_target_npc`) used by the next action. Not confirmed in game. |
| Stop Animation (Graceful) | action | menu.rs:7649 → menu.rs:14867 → hook.rs:8923 `StopScriptedAnim` | 21: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +17; all set | likely works | Wired: sends `StopScriptedAnim`. Not confirmed in game. |
| Stop Animation (Instant Snap) | action | menu.rs:7655 → menu.rs:14867 → hook.rs:8923 `StopScriptedAnim` | 21: `check_ped_has_metaped`, `clear_ped_secondary_task`, `clear_ped_tasks` +17; all set | likely works | Wired: sends `StopScriptedAnim`. Not confirmed in game. |
| *Clips (… / … / Played: …)* | section | menu.rs:7661 | | | |
| (generated) row | action | menu.rs:7674 → menu.rs:14844 → hook.rs:8904 `PlayScriptedAnim` | 21: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +17; all set | likely works | Wired: sends `PlayScriptedAnim`. Not confirmed in game. |
| No Animations Loaded / Matched | info | menu.rs:7682 | - | likely works | Read-only status line (no action). |

### Player > First-Person & Camera
`SubmenuId::PlayerControls`, built at `src/menu.rs:7900`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *First-Person Mode* | section | menu.rs:7912 | | | |
| First-Person Mode | toggle | menu.rs:7913 → menu.rs:17968 → tick hook.rs:4766 `LOOP_EX_DETACHED_CAM` | set in shared tick code after the loop check | duplicate | Same action as Player > "First-Person Mode" (menu.rs:5824). |
| First-Person FOV | slider | menu.rs:7914 → menu.rs:17998 | none (menu value only) | likely works | Wired: stores a menu value (`fp_fov_deg`) used by the next action. Not confirmed in game. |
| Vehicle FP View | slider | menu.rs:7915 → menu.rs:18002 | none (menu value only) | likely works | Wired: stores a menu value (`fp_veh_mode`) used by the next action. Not confirmed in game. |
| FP Eye Height | slider | menu.rs:7916 → menu.rs:17990 | none (menu value only) | likely works | Wired: stores a menu value (`fp_eye_z`) used by the next action. Not confirmed in game. |
| FP Forward Offset | slider | menu.rs:7917 → menu.rs:17994 | none (menu value only) | likely works | Wired: stores a menu value (`fp_fwd_off`) used by the next action. Not confirmed in game. |
| Auto-Hide Body In FP | toggle | menu.rs:7918 → menu.rs:17986 | none (menu value only) | likely works | Wired: stores a menu value (`fp_hide_ped`) used by the next action. Not confirmed in game. |
| Reset First-Person Settings | action | menu.rs:7919 → menu.rs:18006 | none (menu value only) | likely works | Wired: stores a menu value (`fp_eye_z`) used by the next action. Not confirmed in game. |
| *FreeCam* | section | menu.rs:7920 | | | |
| FreeCam | toggle | menu.rs:7921 → menu.rs:18021 → hook.rs:8158 `SetEntityFrozen` → tick hook.rs:4766 `LOOP_EX_DETACHED_CAM` | 4: `current_vehicle`, `phys_freeze`, `phys_unfreeze` +1; all set | duplicate | Same action as Player > "FreeCam" (menu.rs:5825). |
| Mouse Look | toggle | menu.rs:7922 → menu.rs:17570 | none (menu value only) | likely works | Wired: calls `hook::set_freecam_mouse_look`. Not confirmed in game. |
| Look Sensitivity | slider | menu.rs:7923 → menu.rs:17586 | none (menu value only) | likely works | Wired: calls `hook::set_freecam_mouse_look`. Not confirmed in game. |
| Freeze World | toggle | menu.rs:7924 → menu.rs:18121 → tick hook.rs:7335 `LOOP_EX_FREEZE_WORLD` | set in shared tick code after the loop check | likely works | Wired: turns on tick loop `LOOP_EX_FREEZE_WORLD`. Not confirmed in game. |
| Fly Speed | slider | menu.rs:7925 → menu.rs:11417 | none (menu value only) | duplicate | Same action as Player > "Fly Speed" (menu.rs:5827). |
| Teleport Here | action | menu.rs:7926 → menu.rs:18044 → hook.rs:8237 `Teleport` | 14: `current_vehicle`, `entity_ph_inst`, `entity_type` +11; all set | likely works | Wired: sends `Teleport`. Not confirmed in game. |
| FreeCam Keys | menu | menu.rs:7927 | - | duplicate | Second way into a submenu already reachable from Player > "FreeCam Keys" (menu.rs:5828). |
| *Cinema FreeCam Roll & FOV* | section | menu.rs:7934 | | | |
| Camera Roll (Dutch Tilt) | slider | menu.rs:7935 → menu.rs:16714 → hook.rs:9145 `SetCamRollDeg` | none (menu value only) | likely works | Wired: sends `SetCamRollDeg`. Not confirmed in game. |
| Reset Camera Roll (0 deg) | action | menu.rs:7936 → menu.rs:16725 → hook.rs:9145 `SetCamRollDeg` | none (menu value only) | likely works | Wired: sends `SetCamRollDeg`. Not confirmed in game. |
| Camera Vertical FOV | slider | menu.rs:7937 → menu.rs:16536 → hook.rs:8703 `SetCameraFov` → tick hook.rs:4764 `LOOP_EX_CAM_FOV_LOCK` | 4: `cam_director_ptr`, `cam_fov_deg`, `cam_manager_ptr` +1; all set | likely works | Wired: sends `SetCameraFov`; turns on tick loop `LOOP_EX_CAM_FOV_LOCK`. Not confirmed in game. |
| Reset Default Camera FOV | action | menu.rs:7938 → menu.rs:16542 → hook.rs:8703 `SetCameraFov` → tick hook.rs:4764 `LOOP_EX_CAM_FOV_LOCK` | 4: `cam_director_ptr`, `cam_fov_deg`, `cam_manager_ptr` +1; all set | likely works | Wired: sends `SetCameraFov`; turns on tick loop `LOOP_EX_CAM_FOV_LOCK`. Not confirmed in game. |
| *Multi-Point Keyframe Dolly Cam* | section | menu.rs:7939 | | | |
| Dolly Path Status | info | menu.rs:7945 | - | likely works | Read-only status line (no action). |
| Add Camera Keyframe (Current View) | action | menu.rs:7946 → menu.rs:16737 → hook.rs:9148 `DollyAddKeyframe` | 2: `cam_fov_deg`, `cam_mat_base`; all set | likely works | Wired: sends `DollyAddKeyframe`. Not confirmed in game. |
| Play Smooth Dolly Path | toggle | menu.rs:7947 → menu.rs:16749 → hook.rs:9151 `DollySetPlaying` | none (menu value only) | likely works | Wired: sends `DollySetPlaying`. Not confirmed in game. |
| Dolly Segment Duration | slider | menu.rs:7948 → menu.rs:16789 → hook.rs:9151 `DollySetPlaying` | none (menu value only) | likely works | Wired: sends `DollySetPlaying`. Not confirmed in game. |
| Loop Dolly Path | toggle | menu.rs:7949 → menu.rs:16778 → hook.rs:9151 `DollySetPlaying` | none (menu value only) | likely works | Wired: sends `DollySetPlaying`. Not confirmed in game. |
| Stop & Clear All Keyframes | action | menu.rs:7950 → menu.rs:16802 → hook.rs:9158 `DollyClearKeyframes` | none (menu value only) | likely works | Wired: sends `DollyClearKeyframes`. Not confirmed in game. |
| *Native World Time Scale (Slow-Mo / Fast-Mo)* | section | menu.rs:7951 | | | |
| World Time Scale | slider | menu.rs:7952 → menu.rs:16848 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | likely works | Wired: sends `SetTimeScale`. Not confirmed in game. |
| 0.25x Bullet Time | action | menu.rs:7959 → menu.rs:16854 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | likely works | Wired: sends `SetTimeScale`. Not confirmed in game. |
| 0.50x Cinematic Slow-Mo | action | menu.rs:7960 → menu.rs:16854 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | likely works | Wired: sends `SetTimeScale`. Not confirmed in game. |
| 1.00x Normal Speed (Reset) | action | menu.rs:7961 → menu.rs:16854 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | likely works | Wired: sends `SetTimeScale`. Not confirmed in game. |
| 2.00x Fast-Mo Turbo | action | menu.rs:7962 → menu.rs:16854 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | likely works | Wired: sends `SetTimeScale`. Not confirmed in game. |
| *PC Keyboard & Mouse* | section | menu.rs:7964 | | | |
| PC Mouse-Look Mode | toggle | menu.rs:7965 → menu.rs:11423 | none (menu value only) | likely broken | Writes a mouse/pad value into `BRIDGE` that only an uncalled `lib.rs` getter (2101-2145) reads. The input layer that used it is not in this fork. |
| Mouse Sensitivity | slider | menu.rs:7966 → menu.rs:11426 | none (menu value only) | likely broken | Writes a mouse/pad value into `BRIDGE` that only an uncalled `lib.rs` getter (2101-2145) reads. The input layer that used it is not in this fork. |
| Mouse Deadzone Lift | slider | menu.rs:7967 → menu.rs:11432 | none (menu value only) | likely broken | Writes a mouse/pad value into `BRIDGE` that only an uncalled `lib.rs` getter (2101-2145) reads. The input layer that used it is not in this fork. |
| Invert Mouse Y-Axis | toggle | menu.rs:7968 → menu.rs:11438 | none (menu value only) | likely broken | Writes a mouse/pad value into `BRIDGE` that only an uncalled `lib.rs` getter (2101-2145) reads. The input layer that used it is not in this fork. |
| *Input Assists* | section | menu.rs:7969 | | | |
| Auto-Sprint Hold | toggle | menu.rs:7970 → menu.rs:11443 | none (menu value only) | likely broken | Writes a mouse/pad value into `BRIDGE` that only an uncalled `lib.rs` getter (2101-2145) reads. The input layer that used it is not in this fork. |
| Disable Controller Rumble | toggle | menu.rs:7971 → menu.rs:11454 | none (menu value only) | likely broken | Writes a mouse/pad value into `BRIDGE` that only an uncalled `lib.rs` getter (2101-2145) reads. The input layer that used it is not in this fork. |
| Test Controller Rumble | action | menu.rs:7972 → menu.rs:11458 | none (menu value only) | likely broken | Writes a mouse/pad value into `BRIDGE` that only an uncalled `lib.rs` getter (2101-2145) reads. The input layer that used it is not in this fork. |

### Player > FreeCam Keys
`SubmenuId::SettingsFreeCamBinds`, built at `src/menu.rs:10857`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Forward | slider | menu.rs:10865 → menu.rs:17889 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Back | slider | menu.rs:10866 → menu.rs:17889 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Left | slider | menu.rs:10867 → menu.rs:17889 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Right | slider | menu.rs:10868 → menu.rs:17889 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Up | slider | menu.rs:10869 → menu.rs:17889 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Down | slider | menu.rs:10870 → menu.rs:17889 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Fast (hold) | slider | menu.rs:10871 → menu.rs:17889 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Toggle FreeCam | slider | menu.rs:10872 → menu.rs:17889 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| *Presets* | section | menu.rs:10873 | | | |
| WASD + E / Q | action | menu.rs:10874 → menu.rs:17918 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| ZQSD (AZERTY) | action | menu.rs:10875 → menu.rs:17918 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| WASD + Space / Ctrl | action | menu.rs:10876 → menu.rs:17918 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Arrow Keys | action | menu.rs:10877 → menu.rs:17918 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Number Pad | action | menu.rs:10878 → menu.rs:17918 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Reset Keys | action | menu.rs:10879 → menu.rs:17946 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |

### Player > Damage Proofs
`SubmenuId::PlayerProofs`, built at `src/menu.rs:7691`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| All-Proof God Mode | toggle | menu.rs:7700 → menu.rs:11047 → hook.rs:8148 `SetPlayerGodMode` → tick hook.rs:6586 `LOOP_PLAYER_GOD` | 8: `get_damage_proof_comp`, `get_or_create_damage_proof_comp`, `ped_replenish_armor` +5; all set | duplicate | Same action as Player > "Invincibility (God Mode)" (menu.rs:5819). |
| *Individual Damage Proofs* | section | menu.rs:7701 | | | |
| (generated) name | toggle | menu.rs:7704 → menu.rs:11190 → hook.rs:8338 `SetPlayerDamageProofFlag` | 5: `get_damage_proof_comp`, `get_or_create_damage_proof_comp`, `set_damage_proof_comp_flag` +2; all set | likely works | Wired: sends `SetPlayerDamageProofFlag`. Not confirmed in game. |

### Player > Peds, Pets & Bodyguards
`SubmenuId::PedSpawner`, built at `src/menu.rs:7708`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Play As Any Ped (Skin Changer) | menu | menu.rs:7711 | - | duplicate | Second way into a submenu already reachable from Player > "Skin / Model Changer" (menu.rs:5799). |
| NPC Weapons & Combat | menu | menu.rs:7712 | - | likely works | Opens submenu `NpcWeaponAssign` (listed below). |
| Disable All NPCs (Ghost Town) | toggle | menu.rs:7713 → menu.rs:16421 → hook.rs:8159 `SetPedDensity` → tick hook.rs:7350 `LOOP_EX_DISABLE_NPCS` | 20: `current_vehicle`, `destroy_entity`, `local_player_ped` +16; all set | likely works | Wired: sends `SetPedDensity`; turns on tick loop `LOOP_EX_DISABLE_NPCS`. Not confirmed in game. |
| Ped Density Multiplier | slider | menu.rs:7714 → menu.rs:13512 → hook.rs:8159 `SetPedDensity` → tick hook.rs:7350 `LOOP_EX_DISABLE_NPCS` | 20: `current_vehicle`, `destroy_entity`, `local_player_ped` +16; all set | likely works | Wired: sends `SetPedDensity`; turns on tick loop `LOOP_EX_DISABLE_NPCS`. Not confirmed in game. |
| Strip Clothes (Nearby World NPCs) | action | menu.rs:7715 → menu.rs:14285 → hook.rs:8835 `StripNearbyNpcsClothes` | 19: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +15; all set | duplicate | Same action as Player > Skin / Model Changer > Current Skin Outfits & Clothing > "Strip Clothes (Nearby World NPCs)" (menu.rs:6162). |
| Continuous Strip World NPCs | toggle | menu.rs:7716 → menu.rs:14296 → tick hook.rs:7386 `LOOP_EX_STRIP_WORLD_NPCS` | 19: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +15; all set | duplicate | Same action as Player > Skin / Model Changer > Current Skin Outfits & Clothing > "Continuous Strip World NPCs" (menu.rs:6168). |
| *Armed Squad & Combat AI* | section | menu.rs:7717 | | | |
| Active Defenders | info | menu.rs:7718 | - | likely works | Read-only status line (no action). |
| Active Attackers | info | menu.rs:7719 | - | likely works | Read-only status line (no action). |
| Spawn Role | slider | menu.rs:7720 → menu.rs:13763 | none (menu value only) | likely works | Wired: stores a menu value (`ped_spawn_role`) used by the next action. Not confirmed in game. |
| Squad Firearm | slider | menu.rs:7721 → menu.rs:13766 | none (menu value only) | likely works | Wired: stores a menu value (`ped_weapon_idx`) used by the next action. Not confirmed in game. |
| Defender Invincibility | toggle | menu.rs:7722 → menu.rs:13780 | none (menu value only) | likely works | Wired: stores a menu value (`ped_spawn_invincible`) used by the next action. Not confirmed in game. |
| Bodyguards Follow Player | toggle | menu.rs:7723 → menu.rs:11364 → tick hook.rs:6663 `LOOP_BODYGUARD_FOLLOW` | 17: `entity_ph_inst`, `entity_type`, `commit_phys_sync` +13; all set | likely works | Wired: turns on tick loop `LOOP_BODYGUARD_FOLLOW`. Not confirmed in game. |
| Summon Armed Bodyguard | action | menu.rs:7724 → menu.rs:13783 → hook.rs:8360 `SpawnPedEx` | 101: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +97; all set | likely works | Wired: sends `SpawnPedEx`. Not confirmed in game. |
| Summon Armed Attacking Hitman | action | menu.rs:7725 → menu.rs:13802 → hook.rs:8360 `SpawnPedEx` | 101: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +97; all set | likely works | Wired: sends `SpawnPedEx`. Not confirmed in game. |
| Spawn Bodyguard Escort Car | action | menu.rs:7726 → menu.rs:14034 → hook.rs:8563 `SpawnEscortConvoy` | 87: `cam_mat_base`, `cheat_vehicle_handle`, `current_vehicle` +83; all set | likely works | Wired: sends `SpawnEscortConvoy`. Not confirmed in game. |
| *Wave Survival Arena* | section | menu.rs:7733 | | | |
| Wave Survival Status | info | menu.rs:7734 | - | likely works | Read-only status line (no action). |
| (generated) if w9.wave_active {
                        "Restart Wave  | action | menu.rs:7740 → menu.rs:16812 → hook.rs:9161 `StartWaveSurvival` | 13: `destroy_entity`, `is_ped_dead`, `local_player_ped` +9; all set | likely works | Wired: sends `StartWaveSurvival`. Not confirmed in game. |
| Escalate To Next Wave Now | action | menu.rs:7751 → menu.rs:16826 → hook.rs:9167 `AdvanceWaveSurvivalNow` | 12: `is_ped_dead`, `local_player_ped`, `ped_entity_id` +8; all set | likely works | Wired: sends `AdvanceWaveSurvivalNow`. Not confirmed in game. |
| Stop & Despawn Wave Arena | action | menu.rs:7757 → menu.rs:16838 → hook.rs:9164 `StopWaveSurvival` | 7: `destroy_entity`, `local_player_ped`, `ped_pool` +3; all set | likely works | Wired: sends `StopWaveSurvival`. Not confirmed in game. |
| Summon Tamed Pet Companion | action | menu.rs:7765 → menu.rs:16001 → hook.rs:8640 `SummonPetCompanion` | 101: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +97; all set | likely works | Wired: sends `SummonPetCompanion`. Not confirmed in game. |
| Ride Nearest Ped (Mount) | toggle | menu.rs:7766 → menu.rs:16011 → hook.rs:8643 `ToggleRideNearestPed` | 10: `local_player_ped`, `ped_forward_vec`, `ped_pool` +6; all set | likely works | Wired: sends `ToggleRideNearestPed`. Not confirmed in game. |
| Warp Into Nearest Train / Rail Car | action | menu.rs:7767 → menu.rs:16016 → hook.rs:8646 `WarpToNearestTrain` | 21: `current_vehicle`, `get_ped_seat_warp_comp`, `get_script_handle_for_entity` +17; all set | likely works | Wired: sends `WarpToNearestTrain`. Not confirmed in game. |
| Spawn 3v3 3v3 Squad Shootout | action | menu.rs:7768 → menu.rs:13821 → hook.rs:8381 `SpawnGangWarSquad` | 5: `local_player_ped`, `ped_forward_vec`, `ped_pos_packed` +2; all set | likely works | Wired: sends `SpawnGangWarSquad`. Not confirmed in game. |
| Clone Player (Defender Twin) | action | menu.rs:7769 → menu.rs:13839 → hook.rs:8376 `ClonePlayerPed` | 101: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +97; all set | duplicate | Same action as Player > "Clone Player (Defender Twin)" (menu.rs:5855). |
| Clone Player (Evil Attacker) | action | menu.rs:7770 → menu.rs:13839 → hook.rs:8376 `ClonePlayerPed` | 101: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +97; all set | duplicate | Same action as Player > "Clone Player (Evil Attacker)" (menu.rs:5856). |
| Ped Riot Mode (All Brawl) | toggle | menu.rs:7771 → menu.rs:13875 → tick hook.rs:6669 `LOOP_PED_RIOT` | 16: `get_ped_config_flags_comp`, `get_script_handle_for_entity`, `task_combat_ped` +12; all set | likely works | Wired: turns on tick loop `LOOP_PED_RIOT`. Not confirmed in game. |
| *Squad Orders & Cleanup* | section | menu.rs:7772 | | | |
| Order: Attack Nearest Threat | action | menu.rs:7773 → menu.rs:13853 → hook.rs:8387 `CommandDefenders` | 19: `clear_ped_tasks`, `get_script_handle_for_entity`, `is_clip_dict_loaded` +15; all set | likely works | Wired: sends `CommandDefenders`. Not confirmed in game. |
| Order: Regroup & Follow Me | action | menu.rs:7774 → menu.rs:13853 → hook.rs:8387 `CommandDefenders` | 19: `clear_ped_tasks`, `get_script_handle_for_entity`, `is_clip_dict_loaded` +15; all set | likely works | Wired: sends `CommandDefenders`. Not confirmed in game. |
| Order: Hold & Guard Position | action | menu.rs:7775 → menu.rs:13853 → hook.rs:8387 `CommandDefenders` | 19: `clear_ped_tasks`, `get_script_handle_for_entity`, `is_clip_dict_loaded` +15; all set | likely works | Wired: sends `CommandDefenders`. Not confirmed in game. |
| Order: Hands Up (Surrender) | action | menu.rs:7776 → menu.rs:13853 → hook.rs:8387 `CommandDefenders` | 19: `clear_ped_tasks`, `get_script_handle_for_entity`, `is_clip_dict_loaded` +15; all set | likely works | Wired: sends `CommandDefenders`. Not confirmed in game. |
| Arm All Defenders (Selected Gun) | action | menu.rs:7777 → menu.rs:13864 → hook.rs:8388 `ArmAllBodyguards` | 20: `add_item_reason`, `default_slot_hash`, `equip_ped_weapon` +16; all set | likely works | Wired: sends `ArmAllBodyguards`. Not confirmed in game. |
| Dismiss All Attackers | action | menu.rs:7778 → menu.rs:13870 → hook.rs:8391 `ClearAttackers` | 6: `destroy_entity`, `ped_pool`, `pool_elem_size` +2; all set | likely works | Wired: sends `ClearAttackers`. Not confirmed in game. |
| Dismiss All Defenders | action | menu.rs:7779 → menu.rs:11368 → hook.rs:8427 `ClearBodyguards` | 6: `destroy_entity`, `ped_pool`, `pool_elem_size` +2; all set | likely works | Wired: sends `ClearBodyguards`. Not confirmed in game. |
| *Ped Model Catalog* | section | menu.rs:7780 | | | |
| (generated) filter_lbl | action | menu.rs:7787 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| Clear Ped Search | action | menu.rs:7789 → menu.rs:11323 | none (menu value only) | likely works | Wired: stores a menu value (`current_op`) used by the next action. Not confirmed in game. |
| Ped Category Filter | slider | menu.rs:7791 → menu.rs:11329 | none (menu value only) | likely works | Wired: stores a menu value (`ped_filter_idx`) used by the next action. Not confirmed in game. |
| (generated) scan_lbl | action | menu.rs:7797 → menu.rs:11318 | none (menu value only) | duplicate | Same action as Player > Skin / Model Changer > "<&scan_lbl>" (menu.rs:6531). |
| *(generated) header* | section | menu.rs:7805 | | | |
| (generated) row_label | action | menu.rs:7820 → menu.rs:11335 → hook.rs:8360 `SpawnPedEx` | 101: `add_item_reason`, `cam_mat_base`, `default_slot_hash` +97; all set | likely works | Wired: sends `SpawnPedEx`. Not confirmed in game. |
| No Peds Match Filter | info | menu.rs:7836 | - | likely works | Read-only status line (no action). |

### Player > Peds, Pets & Bodyguards > NPC Weapons & Combat
`SubmenuId::NpcWeaponAssign`, built at `src/menu.rs:7841`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *World NPC Weapon Assignment* | section | menu.rs:7846 | | | |
| Selected NPC Weapon | slider | menu.rs:7847 → menu.rs:13766 | none (menu value only) | duplicate | Same action as Player > Peds, Pets & Bodyguards > "Squad Firearm" (menu.rs:7721). |
| Target Search Radius | slider | menu.rs:7854 → menu.rs:15354 | none (menu value only) | likely works | Wired: stores a menu value (`npc_weapon_radius_idx`) used by the next action. Not confirmed in game. |
| Assign Selected Weapon -> Nearest NPC | action | menu.rs:7861 → menu.rs:15359 → hook.rs:8988 `AssignWeaponNearestNpc` | 31: `add_item_reason`, `default_slot_hash`, `check_ped_has_metaped` +27; all set | likely works | Wired: sends `AssignWeaponNearestNpc`. Not confirmed in game. |
| Arm Nearby NPCs (Selected Weapon) | action | menu.rs:7867 → menu.rs:15378 → hook.rs:8994 `AssignWeaponNearbyNpcs` | 31: `add_item_reason`, `default_slot_hash`, `check_ped_has_metaped` +27; all set | likely works | Wired: sends `AssignWeaponNearbyNpcs`. Not confirmed in game. |
| Disarm Nearest NPC | action | menu.rs:7873 → menu.rs:15398 → hook.rs:9001 `DisarmNearestNpc` | 27: `add_item_reason`, `check_ped_has_metaped`, `clear_ped_tasks_both` +23; all set | likely works | Wired: sends `DisarmNearestNpc`. Not confirmed in game. |
| Disarm Nearby NPCs | action | menu.rs:7879 → menu.rs:15411 → hook.rs:9004 `DisarmNearbyNpcs` | 27: `add_item_reason`, `check_ped_has_metaped`, `clear_ped_tasks_both` +23; all set | likely works | Wired: sends `DisarmNearbyNpcs`. Not confirmed in game. |
| *Safety & Telemetry* | section | menu.rs:7885 | | | |
| NPCs Armed / Disarmed | info | menu.rs:7886 | - | likely works | Read-only status line (no action). |
| Rescan Weapons Catalog | action | menu.rs:7892 → menu.rs:12127 | none (menu value only) | likely works | Wired: stores a menu value (`current_op`) used by the next action. Not confirmed in game. |

## Vehicles
`SubmenuId::VehicleOptions`, built at `src/menu.rs:7976`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Sandbox Engine Fuel, Lights & Mods | menu | menu.rs:7977 | - | likely works | Opens submenu `VehicleTechSystems` (listed below). |
| Vehicle Spawner | menu | menu.rs:7978 | - | confirmed-working | Opens the vehicle spawner menu (`VehicleSpawner`), which the person confirmed works. |
| Tuning & Mod IDs | menu | menu.rs:7979 | - | likely works | Opens submenu `VehicleTuningIds` (listed below). |
| Customs | menu | menu.rs:7980 | - | confirmed-working | Opens the vehicle customs menu (`VehicleCustoms`), which the person confirmed works. |
| Dynamic LSC Vehicle Mods | menu | menu.rs:7981 | - | likely works | Opens submenu `VehicleLscMods` (listed below). |
| Extras (1-13) & Per-Channel Neon | menu | menu.rs:7982 | - | likely works | Opens submenu `VehicleExtras` (listed below). |
| Vehicle Doors | menu | menu.rs:7983 | - | likely works | Opens submenu `VehicleDoors` (listed below). |
| Saved Vehicles | menu | menu.rs:7984 | - | likely works | Opens submenu `SavedVehicles` (listed below). |
| *Keyless / Immobilizer Bypass* | section | menu.rs:7985 | | | |
| Disable Clone Key / Unlock All Cars | toggle | menu.rs:7987 → menu.rs:15740 → hook.rs:9037 `SetDisableCloneKey` → tick hook.rs:7483 `LOOP_EX_DISABLE_CLONE_KEY` | 41: `current_vehicle`, `get_veh_door_lock_comp`, `get_veh_fuel_comp` +37; all set | likely works | Wired: sends `SetDisableCloneKey`; turns on tick loop `LOOP_EX_DISABLE_CLONE_KEY`. Not confirmed in game. |
| Unlock & Hotwire Current / Nearest Vehicle Now | action | menu.rs:7994 → menu.rs:15760 → hook.rs:9044 `BypassCurrentOrNearestVehCloneKey` | 39: `current_vehicle`, `get_veh_door_lock_comp`, `get_veh_fuel_comp` +35; all set | likely works | Wired: sends `BypassCurrentOrNearestVehCloneKey`. Not confirmed in game. |
| Grant Key Cloner & Lockpick (Player) | action | menu.rs:8000 → menu.rs:15771 → hook.rs:9047 `GrantPedKeyCloner` | 4: `get_ped_cap_comp`, `local_player_ped`, `ped_cap_flags_off` +1; all set | likely works | Wired: sends `GrantPedKeyCloner`. Not confirmed in game. |
| Immobilizer Telemetry | info | menu.rs:8006 | - | likely works | Read-only status line (no action). |
| *Vehicle Tracker Removal / Sellable Cars* | section | menu.rs:8015 | | | |
| Auto-Disable Vehicle Trackers | toggle | menu.rs:8023 → menu.rs:13063 → hook.rs:9113 `SetDisableVehicleTracker` → tick hook.rs:7484 `LOOP_EX_DISABLE_TRACKER` | 19: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_mod_by_cat` +15; all set | likely works | Wired: sends `SetDisableVehicleTracker`; turns on tick loop `LOOP_EX_DISABLE_TRACKER`. Not confirmed in game. |
| Disable Vehicle Tracker (Sellable) | action | menu.rs:8030 → menu.rs:13085 → hook.rs:9121 `DisableCurrentOrNearestVehTracker` | 19: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_mod_by_cat` +15; all set | likely works | Wired: sends `DisableCurrentOrNearestVehTracker`. Not confirmed in game. |
| Vehicle Tracker Status | info | menu.rs:8036 | - | likely works | Read-only status line (no action). |
| *Vehicle Tools* | section | menu.rs:8042 | | | |
| Fix & Clean Vehicle | action | menu.rs:8043 → menu.rs:11562 → hook.rs:8332 `SetVehicleDirtLevel` | 10: `current_vehicle`, `get_veh_dirt_comp`, `set_veh_dirt_level` +6; all set | likely works | Wired: sends `SetVehicleDirtLevel`, `VehicleRepairSilent`. Not confirmed in game. |
| Flip Vehicle Upright | action | menu.rs:8044 → menu.rs:11571 → hook.rs:8322 `FlipVehicleUpright` | 18: `current_vehicle`, `entity_ph_inst`, `entity_type` +14; all set | likely works | Wired: sends `FlipVehicleUpright`. Not confirmed in game. |
| Warp Into Last Spawned Car | action | menu.rs:8045 → menu.rs:11550 → hook.rs:8316 `WarpIntoLastSpawnedVehicle` | 11: `current_vehicle`, `get_ped_seat_warp_comp`, `get_script_handle_for_entity` +8; all set | likely works | Wired: sends `WarpIntoLastSpawnedVehicle`. Not confirmed in game. |
| Steal Nearest Car Instantly | action | menu.rs:8046 → menu.rs:18087 → hook.rs:8760 `StealNearestVehicle` | 28: `current_vehicle`, `entity_ph_inst`, `entity_type` +24; all set | likely works | Wired: sends `StealNearestVehicle`. Not confirmed in game. |
| Launch Looked-At Car | action | menu.rs:8047 → menu.rs:18079 → hook.rs:8758 `LaunchLookedAtVehicle` | 21: `cam_mat_base`, `current_vehicle`, `entity_ph_inst` +17; all set | likely works | Wired: sends `LaunchLookedAtVehicle`. Not confirmed in game. |
| Explode Looked-At Car | action | menu.rs:8048 → menu.rs:18083 → hook.rs:8759 `ExplodeLookedAtVehicle` | 21: `cam_mat_base`, `current_vehicle`, `entity_ph_inst` +17; all set | likely works | Wired: sends `ExplodeLookedAtVehicle`. Not confirmed in game. |
| Toggle Vehicle Engine | action | menu.rs:8049 → menu.rs:11581 → hook.rs:8334 `ToggleVehicleEngine` | 10: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +6; all set | likely works | Wired: sends `ToggleVehicleEngine`. Not confirmed in game. |
| Delete Current Vehicle | action | menu.rs:8050 → menu.rs:11576 → hook.rs:8323 `DeleteCurrentVehicle` | 19: `current_vehicle`, `entity_ph_inst`, `entity_type` +15; all set | likely works | Wired: sends `DeleteCurrentVehicle`. Not confirmed in game. |
| Invincibility (God Mode) | toggle | menu.rs:8051 → menu.rs:11797 → hook.rs:8149 `SetVehicleGodMode` → tick hook.rs:6592 `LOOP_VEH_GOD` | 12: `current_vehicle`, `get_damage_proof_comp`, `get_or_create_damage_proof_comp` +8; all set | likely works | Wired: sends `SetVehicleGodMode`; turns on tick loop `LOOP_VEH_GOD`. Not confirmed in game. |
| Invisible Vehicle | toggle | menu.rs:8052 → menu.rs:13896 → hook.rs:8394 `SetVehicleInvisible` → tick hook.rs:6675 `LOOP_VEH_INVISIBLE` | 8: `current_vehicle`, `reset_entity_alpha`, `set_entity_alpha` +4; all set | likely works | Wired: sends `SetVehicleInvisible`; turns on tick loop `LOOP_VEH_INVISIBLE`. Not confirmed in game. |
| Freeze Vehicle Position | toggle | menu.rs:8053 → menu.rs:13902 → hook.rs:8395 `SetVehicleFrozen` | 8: `current_vehicle`, `phys_freeze`, `phys_unfreeze` +4; all set | likely works | Wired: sends `SetVehicleFrozen`. Not confirmed in game. |
| Auto-Flip Upright Loop | toggle | menu.rs:8054 → menu.rs:13916 → tick hook.rs:6672 `LOOP_VEH_AUTO_FLIP` | 18: `current_vehicle`, `entity_ph_inst`, `entity_type` +14; all set | likely works | Wired: turns on tick loop `LOOP_VEH_AUTO_FLIP`. Not confirmed in game. |
| Seatbelt | toggle | menu.rs:8055 → menu.rs:11095 → hook.rs:8239 `SetSeatbelt` → tick hook.rs:6607 `LOOP_SEATBELT` | 7: `current_vehicle`, `get_ped_config_flags_comp`, `get_ped_ragdoll_comp` +4; all set | duplicate | Same action as Player > "Seatbelt" (menu.rs:5850). |
| Auto-Repair Loop | toggle | menu.rs:8056 → menu.rs:11813 → tick hook.rs:6595 `LOOP_VEH_AUTO_REPAIR` | 694: `add_item_reason`, `animal_speech_comp_hash`, `animal_vocal_attack` +689; **0 in rvas.json: `metaped_bag_body_backpack_m`** | likely works | Wired: turns on tick loop `LOOP_VEH_AUTO_REPAIR`. Not confirmed in game. |
| Rainbow Paint Mode | toggle | menu.rs:8057 → menu.rs:11817 → tick hook.rs:6515 `LOOP_VEH_RAINBOW` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | likely works | Wired: turns on tick loop `LOOP_VEH_RAINBOW`. Not confirmed in game. |
| Rainbow Underglow Neon | toggle | menu.rs:8058 → menu.rs:13907 → hook.rs:8485 `SetVehicleNeonEnabled` → tick hook.rs:6522 `LOOP_VEH_RAINBOW_NEON` | 15: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +11; all set | likely works | Wired: sends `SetVehicleNeonEnabled`; turns on tick loop `LOOP_VEH_RAINBOW_NEON`. Not confirmed in game. |
| Bulletproof Tires | toggle | menu.rs:8059 → menu.rs:13921 → hook.rs:8396 `SetVehicleBulletproofTires` | 12: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_wheel_comp` +8; all set | likely works | Wired: sends `SetVehicleBulletproofTires`. Not confirmed in game. |
| Drift / Low-Grip Tires | toggle | menu.rs:8060 → menu.rs:13926 → hook.rs:8399 `SetVehicleDriftMode` | 12: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_wheel_comp` +8; all set | likely works | Wired: sends `SetVehicleDriftMode`. Not confirmed in game. |
| Tire Grip Multiplier | slider | menu.rs:8061 → menu.rs:13931 → hook.rs:8400 `SetVehicleGripMult` | 14: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +10; all set | likely works | Wired: sends `SetVehicleGripMult`. Not confirmed in game. |
| Vehicle Gravity | slider | menu.rs:8064 → menu.rs:16041 → hook.rs:8655 `SetVehicleGravityFloat` | 11: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +7; all set | likely works | Wired: sends `SetVehicleGravityFloat`. Not confirmed in game. |
| Engine Power Multiplier | slider | menu.rs:8065 → menu.rs:11609 → tick hook.rs:6456 `LOOP_VEH_POWER` | 8: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +5; all set | likely works | Wired: turns on tick loop `LOOP_VEH_POWER`. Not confirmed in game. |
| Max Speed Uncap | slider | menu.rs:8066 → menu.rs:16047 | none (menu value only) | likely works | Wired: stores a menu value (`veh_max_speed`) used by the next action. Not confirmed in game. |
| Lowered Stance / Slam | slider | menu.rs:8067 → menu.rs:16051 → tick hook.rs:20036 `LOOP_EX_VEH_SLAM_STANCE` | 11: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +7; all set | likely works | Wired: turns on tick loop `LOOP_EX_VEH_SLAM_STANCE`. Not confirmed in game. |
| Slipstream Draft Boost | toggle | menu.rs:8068 → menu.rs:16056 → tick hook.rs:20049 `LOOP_EX_VEH_SLIPSTREAM` | 13: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +9; all set | likely works | Wired: turns on tick loop `LOOP_EX_VEH_SLIPSTREAM`. Not confirmed in game. |
| Vehicle Tow / Winch Magnet | toggle | menu.rs:8069 → menu.rs:16066 → hook.rs:8685 `ToggleVehicleTowMagnet` | 10: `current_vehicle`, `ped_forward_vec`, `ped_pos_packed` +6; all set | likely works | Wired: sends `ToggleVehicleTowMagnet`. Not confirmed in game. |
| PTFX Wheel Fire / Steam Trails | toggle | menu.rs:8070 → menu.rs:16061 → tick hook.rs:20100 `LOOP_EX_PTFX_WHEEL_FIRE` | 8: `current_vehicle`, `add_explosion`, `add_explosion_native` +5; all set | likely works | Wired: turns on tick loop `LOOP_EX_PTFX_WHEEL_FIRE`. Not confirmed in game. |
| High-Security Lock / Unlock | toggle | menu.rs:8071 → menu.rs:16071 → hook.rs:8658 `SetVehicleLockState` | 14: `current_vehicle`, `get_script_handle_for_entity`, `veh_lock_comp_fn` +10; all set | likely works | Wired: sends `SetVehicleLockState`. Not confirmed in game. |
| Engine Power (Native On/Off) | toggle | menu.rs:8072 → menu.rs:16076 → hook.rs:8661 `SetVehicleEnginePower` | 10: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +6; all set | likely works | Wired: sends `SetVehicleEnginePower`. Not confirmed in game. |
| Engine Integrity (Healthy) | toggle | menu.rs:8073 → menu.rs:16081 → hook.rs:8664 `TriggerVehicleAlarm` | 8: `current_vehicle`, `get_script_handle_for_entity`, `veh_set_engine_bit_224` +4; all set | likely works | Wired: sends `TriggerVehicleAlarm`. Not confirmed in game. |
| Vehicle Radio Mute | toggle | menu.rs:8074 → menu.rs:16085 → hook.rs:8667 `SetVehicleRadioMute` | 15: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +11; all set | likely works | Wired: sends `SetVehicleRadioMute`. Not confirmed in game. |
| Ignite Vehicle Engine | action | menu.rs:8075 → menu.rs:16102 → hook.rs:8682 `IgniteVehicleEngine` | 13: `current_vehicle`, `add_explosion`, `add_explosion_native` +9; all set | likely works | Wired: sends `IgniteVehicleEngine`. Not confirmed in game. |
| Horn Boost (E / L3) | toggle | menu.rs:8076 → menu.rs:11832 → tick hook.rs:6450 `LOOP_VEH_HORN_BOOST` | 12: `current_vehicle`, `entity_ph_inst`, `entity_type` +9; all set | likely works | Wired: turns on tick loop `LOOP_VEH_HORN_BOOST`. Not confirmed in game. |
| Vehicle Weapons (Fire/Horn) | toggle | menu.rs:8077 → menu.rs:11598 → tick hook.rs:6459 `LOOP_VEH_WEAPONS` | 8: `current_vehicle`, `add_explosion`, `add_explosion_native` +5; all set | likely works | Wired: turns on tick loop `LOOP_VEH_WEAPONS`. Not confirmed in game. |
| Vehicle Fly Mode | toggle | menu.rs:8078 → menu.rs:11847 → tick hook.rs:6453 `LOOP_VEH_FLY` | 12: `current_vehicle`, `entity_ph_inst`, `entity_type` +9; all set | likely works | Wired: turns on tick loop `LOOP_VEH_FLY`. Not confirmed in game. |
| Drive On Water | toggle | menu.rs:8079 → menu.rs:14080 → tick hook.rs:6487 `LOOP_VEH_DRIVE_ON_WATER` | 8: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +5; all set | likely works | Wired: turns on tick loop `LOOP_VEH_DRIVE_ON_WATER`. Not confirmed in game. |
| Water Plane Height | slider | menu.rs:8080 → menu.rs:14085 | none (menu value only) | likely works | Wired: stores a menu value (`water_plane_z`) used by the next action. Not confirmed in game. |
| Drive On Walls (Downforce) | toggle | menu.rs:8081 → menu.rs:14090 → tick hook.rs:6474 `LOOP_VEH_SUPER_DOWNFORCE` | 5: `current_vehicle`, `ped_forward_vec`, `ped_pos_packed` +2; all set | likely works | Wired: turns on tick loop `LOOP_VEH_SUPER_DOWNFORCE`. Not confirmed in game. |
| Phantom Wedge / Ramp Plow | toggle | menu.rs:8082 → menu.rs:14095 → tick hook.rs:6490 `LOOP_VEH_RAMP_PLOW` | 13: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +9; all set | likely works | Wired: turns on tick loop `LOOP_VEH_RAMP_PLOW`. Not confirmed in game. |
| *Auto-Pilot AI Driver* | section | menu.rs:8083 | | | |
| Auto-Pilot: Drive Waypoint | action | menu.rs:8084 → menu.rs:14057 → hook.rs:8551 `AutoPilotDriveToWaypoint` | 52: `blip_pool`, `current_vehicle`, `get_ped_seat_warp_comp` +48; all set | likely works | Wired: sends `AutoPilotDriveToWaypoint`. Not confirmed in game. |
| Auto-Pilot: Cruise Metro | action | menu.rs:8085 → menu.rs:14062 → hook.rs:8554 `AutoPilotDriveWander` | 17: `current_vehicle`, `get_ped_seat_warp_comp`, `get_script_handle_for_entity` +13; all set | likely works | Wired: sends `AutoPilotDriveWander`. Not confirmed in game. |
| Auto-Pilot: Stop / Cancel | action | menu.rs:8086 → menu.rs:14067 → hook.rs:8557 `AutoPilotStop` | 5: `clear_ped_secondary_task`, `clear_ped_tasks`, `clear_ped_tasks_both` +2; all set | likely works | Wired: sends `AutoPilotStop`. Not confirmed in game. |
| Auto-Pilot Speed | slider | menu.rs:8087 → menu.rs:14072 | none (menu value only) | likely works | Wired: stores a menu value (`autopilot_speed`) used by the next action. Not confirmed in game. |
| Auto-Pilot Style | slider | menu.rs:8088 → menu.rs:14076 | none (menu value only) | likely works | Wired: stores a menu value (`autopilot_style`) used by the next action. Not confirmed in game. |
| Auto-Drive Cruise (RT) | toggle | menu.rs:8090 → menu.rs:11889 | none (menu value only) | likely broken | Writes a mouse/pad value into `BRIDGE` that only an uncalled `lib.rs` getter (2101-2145) reads. The input layer that used it is not in this fork. |
| Speedometer HUD | toggle | menu.rs:8092 → menu.rs:12860 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| *Vehicle Stunts & Launches* | section | menu.rs:8093 | | | |
| Stunt: Nitro Boost Forward | action | menu.rs:8094 → menu.rs:13936 → hook.rs:8401 `VehicleStunt` | 13: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +9; all set | likely works | Wired: sends `VehicleStunt`. Not confirmed in game. |
| Stunt: Reverse Slam (-26 m/s) | action | menu.rs:8095 → menu.rs:13936 → hook.rs:8401 `VehicleStunt` | 13: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +9; all set | likely works | Wired: sends `VehicleStunt`. Not confirmed in game. |
| Stunt: Sky Launch (+22 m/s) | action | menu.rs:8096 → menu.rs:13936 → hook.rs:8401 `VehicleStunt` | 13: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +9; all set | likely works | Wired: sends `VehicleStunt`. Not confirmed in game. |
| Stunt: Side Barrel Kick | action | menu.rs:8097 → menu.rs:13936 → hook.rs:8401 `VehicleStunt` | 13: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +9; all set | likely works | Wired: sends `VehicleStunt`. Not confirmed in game. |

### Vehicles > Sandbox Engine Fuel, Lights & Mods
`SubmenuId::VehicleTechSystems`, built at `src/menu.rs:8100`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Sandbox Engine Real-Time Fuel & Wash* | section | menu.rs:8109 | | | |
| Fuel Tank | info | menu.rs:8110 | - | likely works | Read-only status line (no action). |
| Refill Fuel Tank (100%) | action | menu.rs:8111 → menu.rs:13645 → hook.rs:8505 `RefillVehicleFuel` | 10: `current_vehicle`, `get_veh_fuel_comp`, `veh_refill_fuel_tank` +6; all set | likely works | Wired: sends `RefillVehicleFuel`. Not confirmed in game. |
| Infinite Fuel Loop | toggle | menu.rs:8112 → menu.rs:13650 → hook.rs:8505 `RefillVehicleFuel` → tick hook.rs:6634 `LOOP_VEH_INF_FUEL` | 10: `current_vehicle`, `get_veh_fuel_comp`, `veh_refill_fuel_tank` +6; all set | likely works | Wired: sends `RefillVehicleFuel`; turns on tick loop `LOOP_VEH_INF_FUEL`. Not confirmed in game. |
| Fuel Burn Rate | slider | menu.rs:8113 → menu.rs:14109 → hook.rs:8579 `SetVehicleFuelRate` | 10: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_fuel_comp` +6; all set | likely works | Wired: sends `SetVehicleFuelRate`. Not confirmed in game. |
| 4-Layer Super Wash | action | menu.rs:8114 → menu.rs:13658 → hook.rs:8508 `SuperWashVehicle` | 11: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_dirt_comp` +7; all set | likely works | Wired: sends `SuperWashVehicle`. Not confirmed in game. |
| *Driving Hax (Classic Tide's Trainer)* | section | menu.rs:8115 | | | |
| Car Jump (Space / RB) | toggle | menu.rs:8116 → menu.rs:13716 → tick hook.rs:6465 `LOOP_VEH_CAR_JUMP` | 8: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +5; all set | likely works | Wired: turns on tick loop `LOOP_VEH_CAR_JUMP`. Not confirmed in game. |
| Instant Super Brake (X / LT+A) | toggle | menu.rs:8117 → menu.rs:13721 → tick hook.rs:6468 `LOOP_VEH_SUPER_BRAKE` | 4: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +1; all set | likely works | Wired: turns on tick loop `LOOP_VEH_SUPER_BRAKE`. Not confirmed in game. |
| Sticky Tires / Downforce | toggle | menu.rs:8118 → menu.rs:13726 → tick hook.rs:6471 `LOOP_VEH_STICKY_TIRES` | 5: `current_vehicle`, `ped_forward_vec`, `ped_pos_packed` +2; all set | likely works | Wired: turns on tick loop `LOOP_VEH_STICKY_TIRES`. Not confirmed in game. |
| Vehicle Hop Now (+10.5 m/s) | action | menu.rs:8119 → menu.rs:13731 → hook.rs:8539 `VehicleHopNow` | 13: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +9; all set | likely works | Wired: sends `VehicleHopNow`. Not confirmed in game. |
| Instant Full Stop Now | action | menu.rs:8120 → menu.rs:13734 → hook.rs:8542 `VehicleInstantStop` | 9: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +5; all set | likely works | Wired: sends `VehicleInstantStop`. Not confirmed in game. |
| *Headlights, Siren & Lighting* | section | menu.rs:8121 | | | |
| Headlights Override | toggle | menu.rs:8122 → menu.rs:13664 → hook.rs:8511 `SetVehicleHeadlights` | 12: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +8; all set | likely works | Wired: sends `SetVehicleHeadlights`. Not confirmed in game. |
| High Beams Override | toggle | menu.rs:8123 → menu.rs:13668 → hook.rs:8514 `SetVehicleHighBeams` | 12: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +8; all set | likely works | Wired: sends `SetVehicleHighBeams`. Not confirmed in game. |
| Aux / Interior Lights | toggle | menu.rs:8124 → menu.rs:13672 → hook.rs:8517 `SetVehicleAuxLights` | 9: `current_vehicle`, `get_veh_engine_comp`, `veh_set_lights_ex` +5; all set | likely works | Wired: sends `SetVehicleAuxLights`. Not confirmed in game. |
| Emergency Siren / Beacon | toggle | menu.rs:8125 → menu.rs:13676 → hook.rs:8520 `SetVehicleSiren` | 9: `current_vehicle`, `get_veh_engine_comp`, `veh_set_siren` +5; all set | likely works | Wired: sends `SetVehicleSiren`. Not confirmed in game. |
| Headlight Brightness | slider | menu.rs:8126 → menu.rs:13681 → hook.rs:8523 `SetVehicleLightMult` | 9: `current_vehicle`, `get_veh_engine_comp`, `veh_set_light_mult` +5; all set | likely works | Wired: sends `SetVehicleLightMult`. Not confirmed in game. |
| Light Channel Mode | slider | menu.rs:8127 → menu.rs:13686 → hook.rs:8526 `SetVehicleLightMode` | 9: `current_vehicle`, `get_veh_engine_comp`, `veh_set_light_mode` +5; all set | likely works | Wired: sends `SetVehicleLightMode`. Not confirmed in game. |
| *Hardware Performance Mods* | section | menu.rs:8128 | | | |
| (generated) lbl | toggle | menu.rs:8140 → menu.rs:13690 → hook.rs:8529 `SetVehicleModBit` | 19: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_extra_comp` +15; all set | likely works | Wired: sends `SetVehicleModBit`. Not confirmed in game. |
| *Tire Smoke / Accent RGB* | section | menu.rs:8142 | | | |
| Tire Smoke Red | slider | menu.rs:8143 → menu.rs:13701 → hook.rs:8532 `SetVehicleTireSmokeRgb` | 21: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_extra_comp` +17; all set | likely works | Wired: sends `SetVehicleTireSmokeRgb`. Not confirmed in game. |
| Tire Smoke Green | slider | menu.rs:8144 → menu.rs:13706 → hook.rs:8532 `SetVehicleTireSmokeRgb` | 21: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_extra_comp` +17; all set | likely works | Wired: sends `SetVehicleTireSmokeRgb`. Not confirmed in game. |
| Tire Smoke Blue | slider | menu.rs:8145 → menu.rs:13711 → hook.rs:8532 `SetVehicleTireSmokeRgb` | 21: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_extra_comp` +17; all set | likely works | Wired: sends `SetVehicleTireSmokeRgb`. Not confirmed in game. |

### Vehicles > Vehicle Spawner
`SubmenuId::VehicleSpawner`, built at `src/menu.rs:8148`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| (generated) scan_lbl | action | menu.rs:8156 → menu.rs:11521 | none (menu value only) | confirmed-working | In the vehicle spawner menu the person confirmed works; this exact row was not singled out. |
| Vehicle Category | slider | menu.rs:8158 → menu.rs:11526 | none (menu value only) | confirmed-working | In the vehicle spawner menu the person confirmed works; this exact row was not singled out. |
| (generated) filter_lbl | action | menu.rs:8164 → menu.rs:11037 | none (menu value only) | confirmed-working | In the vehicle spawner menu the person confirmed works; this exact row was not singled out. |
| Clear Search Filter | action | menu.rs:8166 → menu.rs:11555 | none (menu value only) | confirmed-working | In the vehicle spawner menu the person confirmed works; this exact row was not singled out. |
| Input Model Hash64... | action | menu.rs:8168 → menu.rs:11037 | none (menu value only) | confirmed-working | In the vehicle spawner menu the person confirmed works; this exact row was not singled out. |
| Spawn Inside Vehicle | toggle | menu.rs:8169 → menu.rs:11536 | none (menu value only) | confirmed-working | In the vehicle spawner menu the person confirmed works; this exact row was not singled out. |
| Keep Previous Spawned Cars | toggle | menu.rs:8170 → menu.rs:11533 | none (menu value only) | confirmed-working | In the vehicle spawner menu the person confirmed works; this exact row was not singled out. |
| 3D Ghost Preview (Hover) | toggle | menu.rs:8171 → menu.rs:13271 | none (menu value only) | confirmed-working | Person confirmed ghost car preview works in game. |
| Photo Studio: Photograph Missing (…) | action | menu.rs:8180 → menu.rs:14921 | none (menu value only) | likely works | Person reported it "didn't work at all"; fix (tick fast-path) built 2026-12-07, not re-tested in game. Calls `hook::start_photo_booth`. |
| Photo Studio: Retake All | action | menu.rs:8186 → menu.rs:14921 | none (menu value only) | likely works | Person reported it "didn't work at all"; fix (tick fast-path) built 2026-12-07, not re-tested in game. Calls `hook::start_photo_booth`. |
| Snap Vehicle Thumbnail (PNG) | action | menu.rs:8193 → menu.rs:14942 | none (menu value only) | confirmed-working | In the vehicle spawner menu the person confirmed works; this exact row was not singled out. |
| *…* | section | menu.rs:8202 | | | |
| (generated) row_label | action | menu.rs:8212 → menu.rs:11495 → hook.rs:8202 `SpawnVehicleHash64` | 87: `cam_mat_base`, `cheat_vehicle_handle`, `current_vehicle` +83; all set | confirmed-working | In the vehicle spawner menu the person confirmed works; this exact row was not singled out. |
| No Vehicles Match Filter | info | menu.rs:8228 | - | likely works | Read-only status line (no action). |
| *Metro Classics (Launch Game to Scan All)* | section | menu.rs:8231 | | | |
| (generated) name | action | menu.rs:8240 → menu.rs:11464 | none (menu value only) | stub | Built-in name list shown only before the vehicle scan has run; the handler only shows a "Preview Mode" toast and spawns nothing. |
| *Built-In Cheat Vehicles* | section | menu.rs:8257 | | | |
| (generated) v.name | action | menu.rs:8267 → menu.rs:11469 → hook.rs:8202 `SpawnVehicleHash64` | 87: `cam_mat_base`, `cheat_vehicle_handle`, `current_vehicle` +83; all set | confirmed-working | In the vehicle spawner menu the person confirmed works; this exact row was not singled out. |

### Vehicles > Tuning & Mod IDs
`SubmenuId::VehicleTuningIds`, built at `src/menu.rs:8450`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Numeric Mod / Extra & Handling IDs* | section | menu.rs:8488 | | | |
| Livery ID (0-255) | slider | menu.rs:8489 → menu.rs:15272 → hook.rs:8573 `SetVehicleLivery` | 14: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_variation_comp` +10; all set | likely works | Wired: sends `SetVehicleLivery`. Not confirmed in game. |
| Driving Style / Handling ID (0-32) | slider | menu.rs:8496 → menu.rs:15267 → hook.rs:8982 `VehicleSetDrivingStyleId` | 17: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_variation_comp` +13; all set | likely works | Wired: sends `VehicleSetDrivingStyleId`. Not confirmed in game. |
| Bitfield 1 Mod/Extra Slot (0-31) | slider | menu.rs:8503 → menu.rs:15277 | none (menu value only) | likely works | Wired: stores a menu value (`veh_bf1_slot`) used by the next action. Not confirmed in game. |
|   Enable Bitfield 1 Slot #… | toggle | menu.rs:8510 → menu.rs:15281 → hook.rs:8979 `VehicleSetExtraBitfield` | 19: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_extra_comp` +15; all set | likely works | Wired: sends `VehicleSetExtraBitfield`. Not confirmed in game. |
| Bitfield 2 Mod/Extra Slot (0-31) | slider | menu.rs:8517 → menu.rs:15291 | none (menu value only) | likely works | Wired: stores a menu value (`veh_bf2_slot`) used by the next action. Not confirmed in game. |
|   Enable Bitfield 2 Slot #… | toggle | menu.rs:8524 → menu.rs:15295 → hook.rs:8979 `VehicleSetExtraBitfield` | 19: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_extra_comp` +15; all set | likely works | Wired: sends `VehicleSetExtraBitfield`. Not confirmed in game. |
| Tire Compound / Grip Preset | slider | menu.rs:8531 → menu.rs:15305 → hook.rs:8400 `SetVehicleGripMult` | 14: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +10; all set | likely works | Wired: sends `SetVehicleGripMult`. Not confirmed in game. |
| *Paint IDs, Tint, Smoke & Neon* | section | menu.rs:8538 | | | |
| Primary Paint ID (0-159) | slider | menu.rs:8539 → menu.rs:15319 → hook.rs:8985 `VehicleSetPaintPresetId` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | likely works | Wired: sends `VehicleSetPaintPresetId`. Not confirmed in game. |
| Secondary Paint ID (0-159) | slider | menu.rs:8546 → menu.rs:15319 → hook.rs:8985 `VehicleSetPaintPresetId` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | likely works | Wired: sends `VehicleSetPaintPresetId`. Not confirmed in game. |
| Pearl / Sheen Accent ID (0-159) | slider | menu.rs:8553 → menu.rs:15319 → hook.rs:8985 `VehicleSetPaintPresetId` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | likely works | Wired: sends `VehicleSetPaintPresetId`. Not confirmed in game. |
| Trim / Accent Paint ID (0-159) | slider | menu.rs:8560 → menu.rs:15319 → hook.rs:8985 `VehicleSetPaintPresetId` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | likely works | Wired: sends `VehicleSetPaintPresetId`. Not confirmed in game. |
| Window Tint ID (0-5) | slider | menu.rs:8567 → menu.rs:15328 → hook.rs:8670 `SetVehicleTintParam` | 10: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +6; all set | likely works | Wired: sends `SetVehicleTintParam`. Not confirmed in game. |
| Tyre Smoke RGB Preset | slider | menu.rs:8574 → menu.rs:15335 → hook.rs:8532 `SetVehicleTireSmokeRgb` | 21: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_extra_comp` +17; all set | likely works | Wired: sends `SetVehicleTireSmokeRgb`. Not confirmed in game. |
| Neon Tube: Left | toggle | menu.rs:8581 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | likely works | Wired: sends `SetVehicleNeonChannels`, `SetVehicleNeonRgb`. Not confirmed in game. |
| Neon Tube: Right | toggle | menu.rs:8582 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | likely works | Wired: sends `SetVehicleNeonChannels`, `SetVehicleNeonRgb`. Not confirmed in game. |
| Neon Tube: Front | toggle | menu.rs:8583 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | likely works | Wired: sends `SetVehicleNeonChannels`, `SetVehicleNeonRgb`. Not confirmed in game. |
| Neon Tube: Back | toggle | menu.rs:8584 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | likely works | Wired: sends `SetVehicleNeonChannels`, `SetVehicleNeonRgb`. Not confirmed in game. |
| *Performance, Grip & Downforce* | section | menu.rs:8585 | | | |
| Bulletproof Tires | toggle | menu.rs:8586 → menu.rs:13921 → hook.rs:8396 `SetVehicleBulletproofTires` | 12: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_wheel_comp` +8; all set | duplicate | Same action as Vehicles > "Bulletproof Tires" (menu.rs:8059). |
| Drift / Low-Grip Tires | toggle | menu.rs:8587 → menu.rs:13926 → hook.rs:8399 `SetVehicleDriftMode` | 12: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_wheel_comp` +8; all set | duplicate | Same action as Vehicles > "Drift / Low-Grip Tires" (menu.rs:8060). |
| Engine Power Multiplier | slider | menu.rs:8588 → menu.rs:11609 → tick hook.rs:6456 `LOOP_VEH_POWER` | 8: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +5; all set | duplicate | Same action as Vehicles > "Engine Power Multiplier" (menu.rs:8065). |
| Tire Grip Multiplier | slider | menu.rs:8589 → menu.rs:13931 → hook.rs:8400 `SetVehicleGripMult` | 14: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +10; all set | duplicate | Same action as Vehicles > "Tire Grip Multiplier" (menu.rs:8061). |
| Vehicle Downforce / Gravity | slider | menu.rs:8590 → menu.rs:16041 → hook.rs:8655 `SetVehicleGravityFloat` | 11: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +7; all set | duplicate | Same action as Vehicles > "Vehicle Gravity" (menu.rs:8064). |
| Paint Gloss / Wetness | slider | menu.rs:8591 → menu.rs:14100 → hook.rs:8570 `SetVehicleGloss` | 10: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +6; all set | likely works | Wired: sends `SetVehicleGloss`. Not confirmed in game. |
| Dirt / Mud Level | slider | menu.rs:8592 → menu.rs:11669 → hook.rs:8332 `SetVehicleDirtLevel` | 9: `current_vehicle`, `get_veh_dirt_comp`, `set_veh_dirt_level` +5; all set | likely works | Wired: sends `SetVehicleDirtLevel`. Not confirmed in game. |
| Tuning Ops Applied | info | menu.rs:8593 | - | likely works | Read-only status line (no action). |

### Vehicles > Customs
`SubmenuId::VehicleCustoms`, built at `src/menu.rs:8285`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Max Upgrade & Repair (All) | action | menu.rs:8289 → menu.rs:11678 → hook.rs:8582 `MaxUpgradeVehicle` → tick hook.rs:6592 `LOOP_VEH_GOD` | 57: `current_vehicle`, `entity_draw_handler`, `game_heap_free` +53; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| Fix & Wash Vehicle | action | menu.rs:8290 → menu.rs:11562 → hook.rs:8332 `SetVehicleDirtLevel` | 10: `current_vehicle`, `get_veh_dirt_comp`, `set_veh_dirt_level` +6; all set | duplicate | Same action as Vehicles > "Fix & Clean Vehicle" (menu.rs:8043). |
| Tuning & Mod IDs (Numeric) | menu | menu.rs:8291 | - | duplicate | Second way into a submenu already reachable from Vehicles > "Tuning & Mod IDs" (menu.rs:7979). |
| Extras (1-13) & Per-Channel Neon | menu | menu.rs:8292 | - | duplicate | Second way into a submenu already reachable from Vehicles > "Extras (1-13) & Per-Channel Neon" (menu.rs:7982). |
| Saved Vehicles | menu | menu.rs:8293 | - | duplicate | Second way into a submenu already reachable from Vehicles > "Saved Vehicles" (menu.rs:7984). |
| Saved Build Plate Label: […] | action | menu.rs:8294 → menu.rs:11037 | none (menu value only) | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| Vehicle Invincibility | toggle | menu.rs:8295 → menu.rs:11797 → hook.rs:8149 `SetVehicleGodMode` → tick hook.rs:6592 `LOOP_VEH_GOD` | 12: `current_vehicle`, `get_damage_proof_comp`, `get_or_create_damage_proof_comp` +8; all set | duplicate | Same action as Vehicles > "Invincibility (God Mode)" (menu.rs:8051). |
| Rainbow Paint Mode | toggle | menu.rs:8296 → menu.rs:11817 → tick hook.rs:6515 `LOOP_VEH_RAINBOW` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | duplicate | Same action as Vehicles > "Rainbow Paint Mode" (menu.rs:8057). |
| *Mods, Handling & Wash* | section | menu.rs:8297 | | | |
| Driving Style / Handling ID | slider | menu.rs:8298 → menu.rs:11674 → hook.rs:8333 `SetVehicleModKit` | 17: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_variation_comp` +13; all set | duplicate | Same game call as Tuning & Mod IDs > "Driving Style / Handling ID (0-32)": `hook.rs:12772 apply_vehicle_mod_kit` only forwards to `apply_vehicle_driving_style_id`. |
| Livery / Trim Index | slider | menu.rs:8299 → menu.rs:14105 → hook.rs:8573 `SetVehicleLivery` | 14: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_variation_comp` +10; all set | duplicate | Same command (`SetVehicleLivery`) as Tuning & Mod IDs > "Livery ID (0-255)". |
| Paint Gloss / Sheen | slider | menu.rs:8300 → menu.rs:14100 → hook.rs:8570 `SetVehicleGloss` | 10: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +6; all set | duplicate | Same action as Vehicles > Tuning & Mod IDs > "Paint Gloss / Wetness" (menu.rs:8591). |
| Window / Clearcoat Tint | slider | menu.rs:8301 → menu.rs:16089 → hook.rs:8670 `SetVehicleTintParam` | 10: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +6; all set | duplicate | Same command (`SetVehicleTintParam`) as Tuning & Mod IDs > "Window Tint ID" and the LSC window tint presets. |
| Vehicle Opacity (Alpha) | slider | menu.rs:8302 → menu.rs:16094 → hook.rs:8673 `SetVehicleAlpha` | 8: `current_vehicle`, `reset_entity_alpha`, `set_entity_alpha` +4; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| Bulletproof Tires | toggle | menu.rs:8303 → menu.rs:13921 → hook.rs:8396 `SetVehicleBulletproofTires` | 12: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_wheel_comp` +8; all set | duplicate | Same action as Vehicles > "Bulletproof Tires" (menu.rs:8059). |
| Drift / Low-Grip Tires | toggle | menu.rs:8304 → menu.rs:13926 → hook.rs:8399 `SetVehicleDriftMode` | 12: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_wheel_comp` +8; all set | duplicate | Same action as Vehicles > "Drift / Low-Grip Tires" (menu.rs:8060). |
| Tire Grip Multiplier | slider | menu.rs:8305 → menu.rs:13931 → hook.rs:8400 `SetVehicleGripMult` | 14: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +10; all set | duplicate | Same action as Vehicles > "Tire Grip Multiplier" (menu.rs:8061). |
| Engine Power Multiplier | slider | menu.rs:8306 → menu.rs:11609 → tick hook.rs:6456 `LOOP_VEH_POWER` | 8: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +5; all set | duplicate | Same action as Vehicles > "Engine Power Multiplier" (menu.rs:8065). |
| Dirt / Mud Level | slider | menu.rs:8307 → menu.rs:11669 → hook.rs:8332 `SetVehicleDirtLevel` | 9: `current_vehicle`, `get_veh_dirt_comp`, `set_veh_dirt_level` +5; all set | duplicate | Same action as Vehicles > Tuning & Mod IDs > "Dirt / Mud Level" (menu.rs:8592). |
| *Underglow Neon Kit* | section | menu.rs:8308 | | | |
| Neon Lights (All 4 Sides) | toggle | menu.rs:8309 → menu.rs:11633 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
|   Neon Tube: Left | toggle | menu.rs:8310 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | duplicate | Same action as Vehicles > Tuning & Mod IDs > "Neon Tube: Left" (menu.rs:8581). |
|   Neon Tube: Right | toggle | menu.rs:8311 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | duplicate | Same action as Vehicles > Tuning & Mod IDs > "Neon Tube: Right" (menu.rs:8582). |
|   Neon Tube: Front | toggle | menu.rs:8312 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | duplicate | Same action as Vehicles > Tuning & Mod IDs > "Neon Tube: Front" (menu.rs:8583). |
|   Neon Tube: Back | toggle | menu.rs:8313 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | duplicate | Same action as Vehicles > Tuning & Mod IDs > "Neon Tube: Back" (menu.rs:8584). |
| Rainbow Underglow Neon | toggle | menu.rs:8314 → menu.rs:13907 → hook.rs:8485 `SetVehicleNeonEnabled` → tick hook.rs:6522 `LOOP_VEH_RAINBOW_NEON` | 15: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +11; all set | duplicate | Same action as Vehicles > "Rainbow Underglow Neon" (menu.rs:8058). |
| Neon Red | slider | menu.rs:8315 → menu.rs:11648 → hook.rs:8478 `SetVehicleNeonRgb` | 12: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +8; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| Neon Green | slider | menu.rs:8316 → menu.rs:11652 → hook.rs:8478 `SetVehicleNeonRgb` | 12: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +8; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| Neon Blue | slider | menu.rs:8317 → menu.rs:11656 → hook.rs:8478 `SetVehicleNeonRgb` | 12: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +8; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| *Primary Paint RGB* | section | menu.rs:8318 | | | |
| Primary Red | slider | menu.rs:8319 → menu.rs:11862 → hook.rs:8150 `SetVehicleCustomRgb` → tick hook.rs:6515 `LOOP_VEH_RAINBOW` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| Primary Green | slider | menu.rs:8320 → menu.rs:11868 → hook.rs:8150 `SetVehicleCustomRgb` → tick hook.rs:6515 `LOOP_VEH_RAINBOW` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| Primary Blue | slider | menu.rs:8321 → menu.rs:11874 → hook.rs:8150 `SetVehicleCustomRgb` → tick hook.rs:6515 `LOOP_VEH_RAINBOW` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| *Secondary Paint RGB* | section | menu.rs:8322 | | | |
| Secondary Red | slider | menu.rs:8323 → menu.rs:11614 → hook.rs:8324 `SetVehicleSecondaryRgb` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| Secondary Green | slider | menu.rs:8324 → menu.rs:11618 → hook.rs:8324 `SetVehicleSecondaryRgb` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| Secondary Blue | slider | menu.rs:8325 → menu.rs:11622 → hook.rs:8324 `SetVehicleSecondaryRgb` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| *Neon Colour Presets* | section | menu.rs:8326 | | | |
| Neon: … | pick | menu.rs:8329 → menu.rs:11660 → hook.rs:8485 `SetVehicleNeonEnabled` | 15: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +11; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| *Primary Paint Presets* | section | menu.rs:8337 | | | |
| (generated) name | pick | menu.rs:8340 → menu.rs:11880 → hook.rs:8150 `SetVehicleCustomRgb` → tick hook.rs:6515 `LOOP_VEH_RAINBOW` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |
| *Secondary Paint Presets* | section | menu.rs:8348 | | | |
| 2nd: … | pick | menu.rs:8351 → menu.rs:11626 → hook.rs:8324 `SetVehicleSecondaryRgb` | 21: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +17; all set | confirmed-working | In the vehicle customs menu the person confirmed works; this exact row was not singled out. |

### Vehicles > Extras (1-13) & Per-Channel Neon
`SubmenuId::VehicleExtras`, built at `src/menu.rs:8596`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Per-Channel Underglow Neon* | section | menu.rs:8598 | | | |
| Neon Left Channel | toggle | menu.rs:8599 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | duplicate | Same action as Vehicles > Tuning & Mod IDs > "Neon Tube: Left" (menu.rs:8581). |
| Neon Right Channel | toggle | menu.rs:8600 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | duplicate | Same action as Vehicles > Tuning & Mod IDs > "Neon Tube: Right" (menu.rs:8582). |
| Neon Front Channel | toggle | menu.rs:8601 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | duplicate | Same action as Vehicles > Tuning & Mod IDs > "Neon Tube: Front" (menu.rs:8583). |
| Neon Back Channel | toggle | menu.rs:8602 → menu.rs:16021 → hook.rs:8649 `SetVehicleNeonChannels` | 16: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +12; all set | duplicate | Same action as Vehicles > Tuning & Mod IDs > "Neon Tube: Back" (menu.rs:8584). |
| *Audio & Roof / Trim Extras* | section | menu.rs:8603 | | | |
| Subwoofer System (Mod 25) | toggle | menu.rs:8604 → menu.rs:13690 → hook.rs:8529 `SetVehicleModBit` | 19: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_extra_comp` +15; all set | likely works | Wired: sends `SetVehicleModBit`. Not confirmed in game. |
| Vehicle Extra #… | toggle | menu.rs:8607 → menu.rs:16030 → hook.rs:8652 `SetVehicleExtra` | 19: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_extra_comp` +15; all set | likely works | Wired: sends `SetVehicleExtra`. Not confirmed in game. |

### Vehicles > Saved Vehicles
`SubmenuId::SavedVehicles`, built at `src/menu.rs:8648`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Save Current Vehicle Build... (.json) | action | menu.rs:8649 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| Delete Mode (Select To Remove) | toggle | menu.rs:8650 → menu.rs:16608 | none (menu value only) | likely works | Wired: stores a menu value (`saved_vehicle_delete_mode`) used by the next action. Not confirmed in game. |
| *Saved Rides (…)* | section | menu.rs:8657 | | | |
| No Saved Rides Yet | info | menu.rs:8659 | - | likely works | Read-only status line (no action). |
| (generated) label | action | menu.rs:8676 → menu.rs:11695 → hook.rs:9176 `ApplyVehicleLscItem` → tick hook.rs:7483 `LOOP_EX_DISABLE_CLONE_KEY` | 122: `cam_mat_base`, `cheat_vehicle_handle`, `current_vehicle` +118; all set | likely works | Wired: sends `ApplyVehicleLscItem`, `SetDisableCloneKey`, `SetDisableVehicleTracker`; turns on tick loop `LOOP_EX_DISABLE_CLONE_KEY`. Not confirmed in game. In Delete Mode the same row runs `DeleteSavedVehicle` instead. |

### Vehicles > Dynamic LSC Vehicle Mods
`SubmenuId::VehicleLscMods`, built at `src/menu.rs:8361`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Dynamic LSC Quick Actions* | section | menu.rs:8364 | | | |
| Scan Current Vehicle Mod Slots (… Found) | action | menu.rs:8365 → menu.rs:16871 → hook.rs:9173 `ScanVehicleLscMods` | 12: `current_vehicle`, `game_heap_free`, `get_text_by_hash` +8; all set | likely works | Wired: sends `ScanVehicleLscMods`. Not confirmed in game. |
| 1-Click Max Out Vehicle (LSC Full Upgrade) | action | menu.rs:8371 → menu.rs:16882 → hook.rs:9182 `MaxOutVehicleLscMods` | 17: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +13; all set | likely works | Wired: sends `MaxOutVehicleLscMods`. Not confirmed in game. |
| Instant Wash Vehicle (Native) | action | menu.rs:8377 → menu.rs:16947 → hook.rs:9185 `WashVehicleNative` | 11: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_dirt_comp` +7; all set | likely works | Wired: sends `WashVehicleNative`. Not confirmed in game. |
| Headlights (Native) | toggle | menu.rs:8383 → menu.rs:16958 → hook.rs:9188 `SetVehicleHeadlightsNative` | 12: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +8; all set | duplicate | Second headlight implementation; Fuel, Lights & Mods > "Headlights Override" does the same job with another command. |
| High Beams (Native) | toggle | menu.rs:8390 → menu.rs:16964 → hook.rs:9191 `SetVehicleHighbeamsNative` | 12: `current_vehicle`, `get_script_handle_for_entity`, `get_veh_engine_comp` +8; all set | duplicate | Second high-beam implementation; Fuel, Lights & Mods > "High Beams Override" does the same job. |
| *Window Tint Presets (Shader Opacity)* | section | menu.rs:8397 | | | |
| Window Tint: None (0%) | action | menu.rs:8398 → menu.rs:16928 → hook.rs:8670 `SetVehicleTintParam` | 10: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +6; all set | likely works | Wired: sends `SetVehicleTintParam`. Not confirmed in game. |
| Window Tint: Light Smoke (30%) | action | menu.rs:8399 → menu.rs:16928 → hook.rs:8670 `SetVehicleTintParam` | 10: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +6; all set | likely works | Wired: sends `SetVehicleTintParam`. Not confirmed in game. |
| Window Tint: Dark Smoke (55%) | action | menu.rs:8400 → menu.rs:16928 → hook.rs:8670 `SetVehicleTintParam` | 10: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +6; all set | likely works | Wired: sends `SetVehicleTintParam`. Not confirmed in game. |
| Window Tint: Limo (90%) | action | menu.rs:8401 → menu.rs:16928 → hook.rs:8670 `SetVehicleTintParam` | 10: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +6; all set | likely works | Wired: sends `SetVehicleTintParam`. Not confirmed in game. |
| Window Tint: Pure Black (100%) | action | menu.rs:8402 → menu.rs:16928 → hook.rs:8670 `SetVehicleTintParam` | 10: `current_vehicle`, `entity_draw_handler`, `get_script_handle_for_entity` +6; all set | likely works | Wired: sends `SetVehicleTintParam`. Not confirmed in game. |
| *Vehicle Mod Categories (… Slots / … Applied)* | section | menu.rs:8403 | | | |
| No Vehicle Mod Slots Scanned | info | menu.rs:8409 | - | likely works | Read-only status line (no action). |
| (generated) truncate_menu_label(cat.label | slider | menu.rs:8434 → menu.rs:16892 → hook.rs:9176 `ApplyVehicleLscItem` | 9: `current_vehicle`, `get_script_handle_for_entity`, `veh_add_mod_item_native` +5; all set | likely works | Wired: sends `ApplyVehicleLscItem`, `RemoveVehicleLscItem`. Not confirmed in game. |

### Vehicles > Vehicle Doors
`SubmenuId::VehicleDoors`, built at `src/menu.rs:8617`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Open All Doors | action | menu.rs:8618 → menu.rs:11586 → hook.rs:8335 `VehicleDoors` | 11: `current_vehicle`, `get_script_handle_for_entity`, `veh_door_break` +7; all set | likely works | Wired: sends `VehicleDoors`. Not confirmed in game. |
| Shut All Doors | action | menu.rs:8619 → menu.rs:11586 → hook.rs:8335 `VehicleDoors` | 11: `current_vehicle`, `get_script_handle_for_entity`, `veh_door_break` +7; all set | likely works | Wired: sends `VehicleDoors`. Not confirmed in game. |
| Pop / Detach All Doors | action | menu.rs:8620 → menu.rs:11586 → hook.rs:8335 `VehicleDoors` | 11: `current_vehicle`, `get_script_handle_for_entity`, `veh_door_break` +7; all set | likely works | Wired: sends `VehicleDoors`. Not confirmed in game. |
| Latch Open Hood / Roof | action | menu.rs:8621 → menu.rs:16098 → hook.rs:8679 `VehicleDoorLatch` | 8: `current_vehicle`, `get_script_handle_for_entity`, `veh_set_door_control` +4; all set | likely works | Wired: sends `VehicleDoorLatch`. Not confirmed in game. |
| Latch Open Trunk / Tailgate | action | menu.rs:8622 → menu.rs:16098 → hook.rs:8679 `VehicleDoorLatch` | 8: `current_vehicle`, `get_script_handle_for_entity`, `veh_set_door_control` +4; all set | likely works | Wired: sends `VehicleDoorLatch`. Not confirmed in game. |
| *Individual Doors* | section | menu.rs:8623 | | | |
| Open … | action | menu.rs:8633 → menu.rs:11595 → hook.rs:8335 `VehicleDoors` | 11: `current_vehicle`, `get_script_handle_for_entity`, `veh_door_break` +7; all set | likely works | Wired: sends `VehicleDoors`. Not confirmed in game. |
| Shut … | action | menu.rs:8639 → menu.rs:11595 → hook.rs:8335 `VehicleDoors` | 11: `current_vehicle`, `get_script_handle_for_entity`, `veh_door_break` +7; all set | likely works | Wired: sends `VehicleDoors`. Not confirmed in game. |

## Teleport
`SubmenuId::TeleportOptions`, built at `src/menu.rs:8702`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Teleport To Waypoint [F6] | action | menu.rs:8715 → menu.rs:11926 → hook.rs:8743 `TeleportSafe` | 51: `blip_pool`, `current_vehicle`, `entity_ph_inst` +47; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Auto-Teleport To Waypoint | toggle | menu.rs:8716 → menu.rs:16201 → tick hook.rs:7383 `LOOP_EX_AUTO_TP_WAYPOINT` | 51: `blip_pool`, `current_vehicle`, `entity_ph_inst` +47; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Waypoint Manager [Shift+F6] | menu | menu.rs:8717 | - | confirmed-working | Opens the teleport menu (`WaypointManager`), which the person confirmed works. |
| Teleport To Nearest Map POI / Club Blip | action | menu.rs:8718 → menu.rs:14311 → hook.rs:8838 `TeleportToNearestPoiBlip` | 23: `blip_pool`, `current_vehicle`, `entity_ph_inst` +19; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Forward (+5m) | action | menu.rs:8719 → menu.rs:11902 → hook.rs:8237 `Teleport` | 14: `current_vehicle`, `entity_ph_inst`, `entity_type` +11; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Into Nearest Vehicle | action | menu.rs:8720 → menu.rs:11970 → hook.rs:8313 `TeleportIntoNearestVehicle` | 28: `current_vehicle`, `entity_ph_inst`, `entity_type` +24; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Reveal Entire Map (No Fog of War) | toggle | menu.rs:8721 → menu.rs:17678 → hook.rs:9307 `SetRevealFullMap` | 5: `get_fow_mgr`, `set_minimap_fow_enabled`, `fow_layer_revealed_all_off` +2; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Reset Map Fog of War | action | menu.rs:8722 → menu.rs:17698 → hook.rs:9310 `ResetMapFogOfWar` | 6: `get_fow_mgr`, `reset_minimap_fow`, `set_minimap_fow_enabled` +3; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Display Coords (XYZH) | toggle | menu.rs:8723 → menu.rs:12871 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| *Ready To Go & World Atlas* | section | menu.rs:8724 | | | |
| Custom Bookmarks & World Atlas (… + …) | menu | menu.rs:8725 | - | confirmed-working | Opens the teleport menu (`TeleportBookmarks`), which the person confirmed works. |
| Metro Landmarks (… Spots) | menu | menu.rs:8735 | - | confirmed-working | Opens the teleport menu (`TeleportMetro`), which the person confirmed works. |
| *Custom* | section | menu.rs:8736 | | | |
| Custom Coordinates | menu | menu.rs:8737 | - | confirmed-working | Opens the teleport menu (`TeleportCustomCoords`), which the person confirmed works. |
| Favourites (.ini Legacy) | menu | menu.rs:8738 | - | confirmed-working | Opens the teleport menu (`TeleportFavourites`), which the person confirmed works. |

### Teleport > Waypoint Manager [Shift+F6]
`SubmenuId::WaypointManager`, built at `src/menu.rs:8741`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Active Waypoint | info | menu.rs:8749 | - | likely works | Read-only status line (no action). |
| Teleport To Waypoint [F6] | action | menu.rs:8755 → menu.rs:11926 → hook.rs:8743 `TeleportSafe` | 51: `blip_pool`, `current_vehicle`, `entity_ph_inst` +47; all set | duplicate | Same action as Teleport > "Teleport To Waypoint [F6]" (menu.rs:8715). |
| Auto-Teleport To Waypoint | toggle | menu.rs:8761 → menu.rs:16201 → tick hook.rs:7383 `LOOP_EX_AUTO_TP_WAYPOINT` | 51: `blip_pool`, `current_vehicle`, `entity_ph_inst` +47; all set | duplicate | Same action as Teleport > "Auto-Teleport To Waypoint" (menu.rs:8716). |
| F6 / Shift+F6 Hotkeys | toggle | menu.rs:8768 → menu.rs:16219 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Auto-Pilot: Drive To Waypoint | action | menu.rs:8775 → menu.rs:14057 → hook.rs:8551 `AutoPilotDriveToWaypoint` | 52: `blip_pool`, `current_vehicle`, `get_ped_seat_warp_comp` +48; all set | duplicate | Same action as Vehicles > "Auto-Pilot: Drive Waypoint" (menu.rs:8084). |
| *Drop / Plot Waypoint* | section | menu.rs:8781 | | | |
| Drop Waypoint By X, Y... | action | menu.rs:8782 → menu.rs:11037 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Drop Waypoint Ahead (+120m) | action | menu.rs:8788 → menu.rs:16163 → hook.rs:8736 `SetNewWaypoint` | 1: `set_new_waypoint`; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Drop Waypoint Ahead (+500m) | action | menu.rs:8794 → menu.rs:16163 → hook.rs:8736 `SetNewWaypoint` | 1: `set_new_waypoint`; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Drop Waypoint At Landmark (…) | menu | menu.rs:8800 | - | confirmed-working | Opens the teleport menu (`WaypointLandmarks`), which the person confirmed works. |
| Drop Waypoint At Favourite | menu | menu.rs:8806 | - | confirmed-working | Opens the teleport menu (`WaypointFavourites`), which the person confirmed works. |
| *Manage Pin* | section | menu.rs:8812 | | | |
| Save Active Waypoint To Favourites... | action | menu.rs:8813 → menu.rs:11037 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Clear Active Waypoint | action | menu.rs:8819 → menu.rs:16196 → hook.rs:8739 `ClearWaypoint` | 1: `set_waypoint_off`; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |

### Teleport > Waypoint Manager [Shift+F6] > Drop Waypoint At Landmark
`SubmenuId::WaypointLandmarks`, built at `src/menu.rs:8827`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| (generated) name | action | menu.rs:8829 → menu.rs:16182 → hook.rs:8736 `SetNewWaypoint` | 1: `set_new_waypoint`; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |

### Teleport > Waypoint Manager [Shift+F6] > Drop Waypoint At Favourite
`SubmenuId::WaypointFavourites`, built at `src/menu.rs:8838`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| No Saved Favourites | info | menu.rs:8840 | - | likely works | Read-only status line (no action). |
| (generated) fav.name | action | menu.rs:8848 → menu.rs:16189 → hook.rs:8736 `SetNewWaypoint` | 1: `set_new_waypoint`; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |

### Teleport > Custom Bookmarks & World Atlas
`SubmenuId::TeleportBookmarks`, built at `src/menu.rs:8893`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Save Current Spot... (teleports.json) | action | menu.rs:8894 → menu.rs:11037 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Delete Bookmark Mode | toggle | menu.rs:8900 → menu.rs:16629 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| *Custom Bookmarks (…)* | section | menu.rs:8907 | | | |
| No Custom Bookmarks Yet | info | menu.rs:8912 | - | likely works | Read-only status line (no action). |
| (generated) label | action | menu.rs:8939 → menu.rs:16632 → hook.rs:8237 `Teleport` | 14: `current_vehicle`, `entity_ph_inst`, `entity_type` +11; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. In Delete Mode the same row runs `DeleteTeleportBookmark` instead. |
| *World Atlas (… / …)* | section | menu.rs:8954 | | | |
| Atlas Category | slider | menu.rs:8959 → menu.rs:16678 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| World Atlas | info | menu.rs:8967 | - | likely works | Read-only status line (no action). |
| No Matching Locations | info | menu.rs:8974 | - | likely works | Read-only status line (no action). |
| (generated) truncate_menu_label(loc.name | action | menu.rs:8994 → menu.rs:16686 → hook.rs:8237 `Teleport` | 14: `current_vehicle`, `entity_ph_inst`, `entity_type` +11; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |

### Teleport > Metro Landmarks
`SubmenuId::TeleportMetro`, built at `src/menu.rs:8858`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| (generated) name | action | menu.rs:8860 → menu.rs:11977 → hook.rs:8237 `Teleport` | 14: `current_vehicle`, `entity_ph_inst`, `entity_type` +11; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |

### Teleport > Custom Coordinates
`SubmenuId::TeleportCustomCoords`, built at `src/menu.rs:8869`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Grab Player XYZ | action | menu.rs:8870 → menu.rs:11995 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Input X, Y, Z... | action | menu.rs:8871 → menu.rs:11037 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
|   X | slider | menu.rs:8872 → menu.rs:11992 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
|   Y | slider | menu.rs:8873 → menu.rs:11993 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
|   Z | slider | menu.rs:8874 → menu.rs:11994 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Apply Teleport | action | menu.rs:8875 → menu.rs:12009 → hook.rs:8237 `Teleport` | 14: `current_vehicle`, `entity_ph_inst`, `entity_type` +11; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Save To Favourites... | action | menu.rs:8876 → menu.rs:11037 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |

### Teleport > Favourites (.ini Legacy)
`SubmenuId::TeleportFavourites`, built at `src/menu.rs:8879`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Save Named Spot... | action | menu.rs:8880 → menu.rs:11037 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| Quick Save Current XYZ | action | menu.rs:8881 → menu.rs:12030 | none (menu value only) | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |
| *Saved Locations* | section | menu.rs:8882 | | | |
| (generated) fav.name | action | menu.rs:8884 → menu.rs:12039 → hook.rs:8237 `Teleport` | 14: `current_vehicle`, `entity_ph_inst`, `entity_type` +11; all set | confirmed-working | In the teleport menu the person confirmed works; this exact row was not singled out. |

## Weapons
`SubmenuId::WeaponOptions`, built at `src/menu.rs:9004`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Trigger & Reticle* | section | menu.rs:9005 | | | |
| Rapid-Fire Trigger | toggle | menu.rs:9007 → menu.rs:12248 | none (menu value only) | likely broken | Writes a mouse/pad value into `BRIDGE` that only an uncalled `lib.rs` getter (2101-2145) reads. The input layer that used it is not in this fork. |
| Rapid-Fire Rate | slider | menu.rs:9008 → menu.rs:12259 | none (menu value only) | likely broken | Writes a mouse/pad value into `BRIDGE` that only an uncalled `lib.rs` getter (2101-2145) reads. The input layer that used it is not in this fork. |
| Custom Reticle | slider | menu.rs:9010 → menu.rs:12880 | none (menu value only) | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| *Ammo & Melee Hax* | section | menu.rs:9011 | | | |
| Explosive Ammo | toggle | menu.rs:9012 → menu.rs:12178 → tick hook.rs:6421 `LOOP_EXPLOSIVE_AMMO` | set in shared tick code after the loop check | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Fire Ammo | toggle | menu.rs:9013 → menu.rs:12193 → tick hook.rs:6424 `LOOP_FIRE_AMMO` | set in shared tick code after the loop check | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Explosive Melee | toggle | menu.rs:9014 → menu.rs:12208 → tick hook.rs:6427 `LOOP_EXPLOSIVE_MELEE` | set in shared tick code after the loop check | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| *Special Physics, Fun Guns & Launcher Guns* | section | menu.rs:9015 | | | |
| Fun Gun Mods & Bullet FX (22 Guns) | menu | menu.rs:9016 | - | likely works | Opens submenu `WeaponFunMods` (listed below). |
| Gravity Gun (Aim & Launch) | menu | menu.rs:9017 | - | likely works | Opens submenu `GravityGun` (listed below). |
| Vehicle Launch Gun | menu | menu.rs:9018 | - | likely works | Opens submenu `VehicleLaunchGun` (listed below). |
| *Arsenal (Physical Inventory Slots)* | section | menu.rs:9019 | | | |
| Give Balanced Wheel Loadout | action | menu.rs:9020 → menu.rs:12056 | none (menu value only) | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Refill All Ammo | action | menu.rs:9034 → menu.rs:12089 → hook.rs:8302 `RefillAllAmmo` | 24: `add_item_reason`, `get_current_weapon`, `get_ped_inv_alt` +21; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Remove All Weapons | action | menu.rs:9035 → menu.rs:12082 → hook.rs:8301 `RemoveAllWeapons` | 13: `add_item_reason`, `get_ped_inv_alt`, `get_ped_inventory` +10; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| NPC Weapons & Combat | menu | menu.rs:9036 | - | duplicate | Second way into a submenu already reachable from Player > Peds, Pets & Bodyguards > "NPC Weapons & Combat" (menu.rs:7712). |
| Assign Selected Weapon -> Nearest NPC | action | menu.rs:9037 → menu.rs:15359 → hook.rs:8988 `AssignWeaponNearestNpc` | 31: `add_item_reason`, `default_slot_hash`, `check_ped_has_metaped` +27; all set | duplicate | Same action as Player > Peds, Pets & Bodyguards > NPC Weapons & Combat > "Assign Selected Weapon -> Nearest NPC" (menu.rs:7861). |
| *Weapon Maintenance & Wear* | section | menu.rs:9038 | | | |
| Weapon Attachments & Optics (…) | menu | menu.rs:9039 | - | likely works | Opens submenu `WeaponAttachments` (listed below). |
| No Weapon Degradation | toggle | menu.rs:9045 → menu.rs:13737 → hook.rs:8545 `CleanActiveWeapon` → tick hook.rs:6644 `LOOP_NO_WEP_DEGRADATION` | 34: `entity_type`, `get_current_weapon`, `get_ped_config_flags_comp` +30; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Clean Active Weapon (0% Wear) | action | menu.rs:9046 → menu.rs:13746 → hook.rs:8545 `CleanActiveWeapon` | 30: `entity_type`, `get_current_weapon`, `get_ped_held_weapon_obj` +26; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Weapon Soot Wear | slider | menu.rs:9047 → menu.rs:16123 → hook.rs:8691 `SetWeaponWearChannels` | 30: `entity_type`, `get_current_weapon`, `get_ped_held_weapon_obj` +26; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Weapon Dirt / Mud Wear | slider | menu.rs:9048 → menu.rs:16128 → hook.rs:8691 `SetWeaponWearChannels` | 30: `entity_type`, `get_current_weapon`, `get_ped_held_weapon_obj` +26; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Weapon Rust Wear | slider | menu.rs:9049 → menu.rs:16133 → hook.rs:8691 `SetWeaponWearChannels` | 30: `entity_type`, `get_current_weapon`, `get_ped_held_weapon_obj` +26; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Weapon Flashlight / Laser | toggle | menu.rs:9050 → menu.rs:14119 → hook.rs:8585 `SetWeaponFlashlight` | 24: `get_current_weapon`, `get_ped_held_weapon_obj`, `get_ped_weapon_mgr` +20; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Fast / Unpenalized Reloads | toggle | menu.rs:9051 → menu.rs:13751 → hook.rs:8500 `SetPedConfigFlag` | 5: `get_ped_config_flags_comp`, `local_player_ped`, `ped_config_flags_base` +2; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Cycle Active Ammo Variant | action | menu.rs:9052 → menu.rs:13756 → hook.rs:8548 `CycleWeaponAmmoType` | 14: `add_item_reason`, `get_current_weapon`, `get_ped_inv_alt` +11; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Explosion Type (69-Tag Engine) | slider | menu.rs:9053 → menu.rs:16107 | none (menu value only) | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. Label says "69-Tag Engine"; `EXPLOSION_TAGS` (`menu.rs:1614`) has 16 entries. |
| Soft-Lock Aimbot (RMB+LMB / LT+RT) | toggle | menu.rs:9060 → menu.rs:14114 → tick hook.rs:6477 `LOOP_AIMBOT` | 18: `cam_mat_base`, `current_vehicle`, `entity_ph_inst` +14; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Triggerbot (Auto-Fire on RMB / LT) | toggle | menu.rs:9061 → menu.rs:16113 → tick hook.rs:20061 `LOOP_EX_TRIGGERBOT` | 15: `cam_mat_base`, `current_vehicle`, `add_explosion` +11; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Tranquilizer / Knockout Rounds | toggle | menu.rs:9062 → menu.rs:16118 → tick hook.rs:20079 `LOOP_EX_TRANQ_ROUNDS` | 17: `cam_mat_base`, `current_vehicle`, `entity_ph_inst` +13; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Fun Gun Mode (22 Guns) | slider | menu.rs:9063 → menu.rs:12108 → tick hook.rs:6462 `LOOP_FUN_GUN` | 167: `add_item_reason`, `cam_mat_base`, `cheat_vehicle_handle` +163; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Engine Rapid Fire (CWeaponInfo) | toggle | menu.rs:9064 → menu.rs:16970 → hook.rs:9194 `SetRapidFire` | 12: `get_current_weapon`, `get_ped_weapon_mgr`, `item_info_wep_ptr` +9; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Rapid Fire Multiplier | slider | menu.rs:9065 → menu.rs:16988 → hook.rs:9194 `SetRapidFire` | 12: `get_current_weapon`, `get_ped_weapon_mgr`, `item_info_wep_ptr` +9; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Infinite Ammo | toggle | menu.rs:9066 → menu.rs:12146 → hook.rs:8265 `SetWeaponInfAmmo` → tick hook.rs:6613 `LOOP_INF_AMMO` | 9: `get_current_weapon`, `get_ped_inv_alt`, `get_ped_inventory` +6; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| No Reload | toggle | menu.rs:9067 → menu.rs:12162 → hook.rs:8266 `SetWeaponNoReload` → tick hook.rs:6504 `LOOP_NO_RELOAD` | 11: `get_current_weapon`, `get_ped_ammo_comp`, `get_ped_inv_alt` +8; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Instant Refill Weapon Ammo (Native) | action | menu.rs:9068 → menu.rs:17001 → hook.rs:9206 `InstantRefillWeaponAmmo` | 10: `get_current_weapon`, `get_ped_inv_alt`, `get_ped_inventory` +7; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| One-Hit Kill | toggle | menu.rs:9069 → menu.rs:12223 → hook.rs:8267 `SetDamageMult` → tick hook.rs:6616 `LOOP_ONE_HIT_KILL` | 4: `get_ped_damage_comp`, `local_player_ped`, `ped_damage_mult_off` +1; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Damage Multiplier | slider | menu.rs:9070 → menu.rs:12241 → hook.rs:8267 `SetDamageMult` → tick hook.rs:6618 `LOOP_DAMAGE_MULT` | 4: `get_ped_damage_comp`, `local_player_ped`, `ped_damage_mult_off` +1; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| (generated) scan_w_lbl | action | menu.rs:9076 → menu.rs:12127 | none (menu value only) | duplicate | Same action as Player > Peds, Pets & Bodyguards > NPC Weapons & Combat > "Rescan Weapons Catalog" (menu.rs:7892). |
| Weapon Category | slider | menu.rs:9078 → menu.rs:12096 | none (menu value only) | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| (generated) wsearch_lbl | action | menu.rs:9084 → menu.rs:11037 | none (menu value only) | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| Clear Weapon Search | action | menu.rs:9086 → menu.rs:12102 | none (menu value only) | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| *(generated) header* | section | menu.rs:9095 | | | |
| (generated) row_label | action | menu.rs:9105 → menu.rs:12132 → hook.rs:8244 `GiveWeapon` | 27: `add_item_reason`, `default_slot_hash`, `check_ped_has_metaped` +24; all set | confirmed-working | In the weapons menu the person confirmed works; this exact row was not singled out. |
| No Weapons Match Filter | info | menu.rs:9121 | - | likely works | Read-only status line (no action). |

### Weapons > Fun Gun Mods & Bullet FX (22 Guns)
`SubmenuId::WeaponFunMods`, built at `src/menu.rs:9588`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *WorldProbe 3D Raycast Fun Guns* | section | menu.rs:9590 | | | |
| WorldProbe 3D Raycast Hits | info | menu.rs:9591 | - | likely works | Read-only status line (no action). |
| Fun Gun Mode (22 Guns) | slider | menu.rs:9597 → menu.rs:12108 → tick hook.rs:6462 `LOOP_FUN_GUN` | 167: `add_item_reason`, `cam_mat_base`, `cheat_vehicle_handle` +163; all set | duplicate | Same action as Weapons > "Fun Gun Mode (22 Guns)" (menu.rs:9063). |
| Explosion Tag (69-Tag Engine) | slider | menu.rs:9604 → menu.rs:16107 | none (menu value only) | duplicate | Same action as Weapons > "Explosion Type (69-Tag Engine)" (menu.rs:9053). Label says "69-Tag Engine"; `EXPLOSION_TAGS` (`menu.rs:1614`) has 16 entries. |
| *Fire Rate, Damage & Ammo* | section | menu.rs:9611 | | | |
| Engine Rapid Fire (CWeaponInfo) | toggle | menu.rs:9612 → menu.rs:16970 → hook.rs:9194 `SetRapidFire` | 12: `get_current_weapon`, `get_ped_weapon_mgr`, `item_info_wep_ptr` +9; all set | duplicate | Same action as Weapons > "Engine Rapid Fire (CWeaponInfo)" (menu.rs:9064). |
| Rapid Fire Multiplier | slider | menu.rs:9619 → menu.rs:16988 → hook.rs:9194 `SetRapidFire` | 12: `get_current_weapon`, `get_ped_weapon_mgr`, `item_info_wep_ptr` +9; all set | duplicate | Same action as Weapons > "Rapid Fire Multiplier" (menu.rs:9065). |
| One-Hit Kill (1000x Native) | toggle | menu.rs:9626 → menu.rs:12223 → hook.rs:8267 `SetDamageMult` → tick hook.rs:6616 `LOOP_ONE_HIT_KILL` | 4: `get_ped_damage_comp`, `local_player_ped`, `ped_damage_mult_off` +1; all set | duplicate | Same action as Weapons > "One-Hit Kill" (menu.rs:9069). |
| Instant Refill Ammo (Native) | action | menu.rs:9633 → menu.rs:17001 → hook.rs:9206 `InstantRefillWeaponAmmo` | 10: `get_current_weapon`, `get_ped_inv_alt`, `get_ped_inventory` +7; all set | duplicate | Same action as Weapons > "Instant Refill Weapon Ammo (Native)" (menu.rs:9068). |
| *Native Bullet & Fire FX* | section | menu.rs:9639 | | | |
| Explosive Ammo (Native Flag) | toggle | menu.rs:9640 → menu.rs:12178 → tick hook.rs:6421 `LOOP_EXPLOSIVE_AMMO` | set in shared tick code after the loop check | duplicate | Same action as Weapons > "Explosive Ammo" (menu.rs:9012). |
| Fire Ammo (Native Flag) | toggle | menu.rs:9641 → menu.rs:12193 → tick hook.rs:6424 `LOOP_FIRE_AMMO` | set in shared tick code after the loop check | duplicate | Same action as Weapons > "Fire Ammo" (menu.rs:9013). |
| Explosive Melee (Native Flag) | toggle | menu.rs:9642 → menu.rs:12208 → tick hook.rs:6427 `LOOP_EXPLOSIVE_MELEE` | set in shared tick code after the loop check | duplicate | Same action as Weapons > "Explosive Melee" (menu.rs:9014). |
| Start World Fire At Crosshair (20s) | action | menu.rs:9643 → menu.rs:17021 → hook.rs:9212 `StartWorldFireAtCrosshair` | 11: `cam_mat_base`, `add_explosion`, `add_explosion_native` +8; all set | likely works | Wired: sends `StartWorldFireAtCrosshair`. Not confirmed in game. |
| Extinguish Self & Nearby Fire | action | menu.rs:9649 → menu.rs:17011 → hook.rs:9209 `ExtinguishPlayerAndNearbyFire` | 13: `current_vehicle`, `stop_entity_fire`, `local_player_ped` +9; all set | likely works | Wired: sends `ExtinguishPlayerAndNearbyFire`. Not confirmed in game. |

### Weapons > Gravity Gun (Aim & Launch)
`SubmenuId::GravityGun`, built at `src/menu.rs:9126`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Gravity Gun Controls* | section | menu.rs:9134 | | | |
| Gravity Gun (RMB/LT Hold, LMB/RT Fire) | toggle | menu.rs:9135 → menu.rs:14377 → tick hook.rs:7546 `LOOP_EX_GRAVITY_GUN` | 27: `cam_mat_base`, `current_vehicle`, `entity_ph_inst` +23; all set | likely works | Wired: turns on tick loop `LOOP_EX_GRAVITY_GUN`; calls `hook::set_gravity_gun_params`. Not confirmed in game. |
| Hold Distance | slider | menu.rs:9142 → menu.rs:14397 | none (menu value only) | likely works | Wired: calls `hook::set_gravity_gun_params`. Not confirmed in game. |
| Launch Force | slider | menu.rs:9149 → menu.rs:14407 | none (menu value only) | likely works | Wired: calls `hook::set_gravity_gun_params`. Not confirmed in game. |
| Include Props / Objects | toggle | menu.rs:9156 → menu.rs:14417 | none (menu value only) | likely works | Wired: calls `hook::set_gravity_gun_params`. Not confirmed in game. |
| *Status* | section | menu.rs:9163 | | | |
| Gravity Gun State | info | menu.rs:9164 | - | likely works | Read-only status line (no action). |

### Weapons > Vehicle Launch Gun
`SubmenuId::VehicleLaunchGun`, built at `src/menu.rs:9172`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Vehicle Launch Gun* | section | menu.rs:9174 | | | |
| Vehicle Launch Gun (LMB / RT) | toggle | menu.rs:9175 → menu.rs:14426 → tick hook.rs:7547 `LOOP_EX_CAR_LAUNCH_GUN` | 89: `cam_mat_base`, `cheat_vehicle_handle`, `current_vehicle` +85; all set | likely works | Wired: turns on tick loop `LOOP_EX_CAR_LAUNCH_GUN`; calls `hook::set_car_launch_params`. Not confirmed in game. |
| Launch Speed | slider | menu.rs:9182 → menu.rs:14442 | none (menu value only) | likely works | Wired: calls `hook::set_car_launch_params`. Not confirmed in game. |
| Randomize Vehicle Model | toggle | menu.rs:9189 → menu.rs:14448 | none (menu value only) | likely works | Wired: calls `hook::set_car_launch_params`. Not confirmed in game. |
| Clear Launched Vehicles | action | menu.rs:9196 → menu.rs:14453 → hook.rs:8850 `ClearLaunchedVehicles` | 7: `current_vehicle`, `destroy_entity`, `pool_elem_size` +3; all set | likely works | Wired: sends `ClearLaunchedVehicles`. Not confirmed in game. |
| *Ring Status* | section | menu.rs:9202 | | | |
| Active Launched Cars | info | menu.rs:9203 | - | likely works | Read-only status line (no action). |

### Weapons > Weapon Attachments & Optics
`SubmenuId::WeaponAttachments`, built at `src/menu.rs:9657`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Weapon Flashlight / Laser | toggle | menu.rs:9658 → menu.rs:14119 → hook.rs:8585 `SetWeaponFlashlight` | 24: `get_current_weapon`, `get_ped_held_weapon_obj`, `get_ped_weapon_mgr` +20; all set | duplicate | Same action as Weapons > "Weapon Flashlight / Laser" (menu.rs:9050). |
| (generated) scan_lbl | action | menu.rs:9664 → menu.rs:16138 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Remove Last 3D Component (0x…) | action | menu.rs:9666 → menu.rs:16153 → hook.rs:8749 `RemoveWeaponAttachment` | 24: `get_current_weapon`, `get_ped_held_weapon_obj`, `get_ped_weapon_mgr` +20; all set | likely works | Wired: sends `RemoveWeaponAttachment`. Not confirmed in game. |
| *Discovered Attachments (…)* | section | menu.rs:9673 | | | |
| No Attachments Scanned Yet | info | menu.rs:9675 | - | likely works | Read-only status line (no action). |
| … [… / …] | action | menu.rs:9679 → menu.rs:16141 → hook.rs:8688 `EquipWeaponAttachment` | 33: `add_item_reason`, `get_current_weapon`, `get_ped_held_weapon_obj` +29; all set | likely works | Wired: sends `EquipWeaponAttachment`. Not confirmed in game. |

## Weather
`SubmenuId::WeatherLighting`, built at `src/menu.rs:9689`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Direct Engine Weather* | section | menu.rs:9690 | | | |
| Engine Weather | slider | menu.rs:9705 → menu.rs:12369 | none (menu value only) | confirmed-working | In the weather menu the person confirmed works; this exact row was not singled out. |
| Lock Engine Weather | toggle | menu.rs:9706 → menu.rs:12373 → hook.rs:8196 `ForceWeather` | 8: `force_weather`, `weather_clear_persist`, `weather_clear_scripted` +5; all set | confirmed-working | In the weather menu the person confirmed works; this exact row was not singled out. |
| Set Weather Now | action | menu.rs:9707 → menu.rs:12404 → hook.rs:8196 `ForceWeather` | 8: `force_weather`, `weather_set_lock`, `weather_set_persist` +5; all set | confirmed-working | In the weather menu the person confirmed works; this exact row was not singled out. |
| Cycle Weather | action | menu.rs:9708 → menu.rs:12432 → hook.rs:8196 `ForceWeather` | 4: `force_weather`, `weather_set_lock`, `weather_set_persist` +1; all set | confirmed-working | In the weather menu the person confirmed works; this exact row was not singled out. |
| Weather / Wind Intensity | slider | menu.rs:9709 → menu.rs:16516 → hook.rs:8694 `SetWeatherIntensity` | 1: `weather_set_intensity`; all set | confirmed-working | In the weather menu the person confirmed works; this exact row was not singled out. |
| Native Engine Night Vision FX | toggle | menu.rs:9710 → menu.rs:16521 → hook.rs:8697 `SetNativeVisionFx` | 3: `gfx_set_nightvision_fx`, `gfx_set_thermal_fx`, `nightvision_fx_flag`; all set | confirmed-working | In the weather menu the person confirmed works; this exact row was not singled out. |
| Native Engine Thermal FX | toggle | menu.rs:9711 → menu.rs:16526 → hook.rs:8697 `SetNativeVisionFx` | 3: `gfx_set_nightvision_fx`, `gfx_set_thermal_fx`, `nightvision_fx_flag`; all set | confirmed-working | In the weather menu the person confirmed works; this exact row was not singled out. |
| Launch Firework Show. (6 Bursts) | action | menu.rs:9712 → menu.rs:16531 → hook.rs:8700 `LaunchFireworkShow` | 8: `add_explosion`, `add_explosion_native`, `expl_substruct_ctor` +5; all set | confirmed-working | In the weather menu the person confirmed works; this exact row was not singled out. |
| Reveal Entire Map (No Fog of War) | toggle | menu.rs:9713 → menu.rs:17678 → hook.rs:9307 `SetRevealFullMap` | 5: `get_fow_mgr`, `set_minimap_fow_enabled`, `fow_layer_revealed_all_off` +2; all set | duplicate | Same action as Teleport > "Reveal Entire Map (No Fog of War)" (menu.rs:8721). |
| Reset Map Fog of War | action | menu.rs:9714 → menu.rs:17698 → hook.rs:9310 `ResetMapFogOfWar` | 6: `get_fow_mgr`, `reset_minimap_fow`, `set_minimap_fow_enabled` +3; all set | duplicate | Same action as Teleport > "Reset Map Fog of War" (menu.rs:8722). |
| *Snow Lab (experimental)* | section | menu.rs:9715 | | | |
| Snow Lab: Unused Precip (+0x14) | slider | menu.rs:9716 → menu.rs:16483 | 4: `weather_next_type`, `weather_prev_type`, `weather_struct` +1; all set | likely broken | docs/KNOWN_ISSUES.md: "the Snow Lab writes show nothing" (no snow weather type in the game data). |
| Snow Lab: Frozen Precip (+0x1C) | slider | menu.rs:9723 → menu.rs:16483 | 4: `weather_next_type`, `weather_prev_type`, `weather_struct` +1; all set | likely broken | docs/KNOWN_ISSUES.md: "the Snow Lab writes show nothing". |
| Snow Lab: Reset (… changed) | action | menu.rs:9730 → menu.rs:16507 | none (menu value only) | likely broken | Resets the Snow Lab writes, which do nothing visible (docs/KNOWN_ISSUES.md). |
| Rescan Weathers (… Found) | action | menu.rs:9736 → menu.rs:12350 | none (menu value only) | confirmed-working | In the weather menu the person confirmed works; this exact row was not singled out. |
| *Sandbox Engine Weathers* | section | menu.rs:9743 | | | |
| (generated) w.name | pick | menu.rs:9747 → menu.rs:12353 → hook.rs:8196 `ForceWeather` | 8: `force_weather`, `weather_set_lock`, `weather_set_persist` +5; all set | confirmed-working | In the weather menu the person confirmed works; this exact row was not singled out. |
| *Mood Presets* | section | menu.rs:9765 | | | |
| (generated) p.name | pick | menu.rs:9768 → menu.rs:12266 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |
| *Ambient GI & SSAO* | section | menu.rs:9784 | | | |
| Ambient Brightness | slider | menu.rs:9785 → menu.rs:12284 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |
| Ambient Sky Tint | menu | menu.rs:9786 | - | likely works | Opens submenu `WeatherTint` (listed below). |
| SSAO Strength | slider | menu.rs:9788 → menu.rs:12318 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |
| SSAO Radius | slider | menu.rs:9789 → menu.rs:12324 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |
| Hemisphere Bounce | toggle | menu.rs:9790 → menu.rs:12330 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |
| EMP / Blackout | toggle | menu.rs:9791 → menu.rs:12335 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |
| Reset Lighting | action | menu.rs:9792 → menu.rs:12347 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |

### Weather > Ambient Sky Tint
`SubmenuId::WeatherTint`, built at `src/menu.rs:9796`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Red | slider | menu.rs:9798 → menu.rs:12291 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |
| Green | slider | menu.rs:9799 → menu.rs:12297 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |
| Blue | slider | menu.rs:9800 → menu.rs:12303 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |
| *Presets* | section | menu.rs:9801 | | | |
| (generated) name | pick | menu.rs:9804 → menu.rs:12309 | none (menu value only) | likely broken | Writes the ambient-lighting values (`BRIDGE.ambient_*`); only `lib.rs:2147 live_ambient_override` reads them and nothing calls it. The renderer that used them is not in this fork. |

## Time
`SubmenuId::TimeOptions`, built at `src/menu.rs:9814`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *World Clock* | section | menu.rs:9816 | | | |
| Hour | slider | menu.rs:9817 → menu.rs:12465 | none (menu value only) | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| Minute | slider | menu.rs:9818 → menu.rs:12470 | none (menu value only) | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| Pause Clock | toggle | menu.rs:9819 → menu.rs:12489 → hook.rs:8219 `SetClockPaused` | 1: `clock_pause_flag`; all set | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| Sync With System | toggle | menu.rs:9820 → menu.rs:12503 | none (menu value only) | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| Day Cycle Speed | slider | menu.rs:9821 → menu.rs:12482 → hook.rs:8222 `SetClockMsPerMinute` | 1: `clock_set_ms_per_minute`; all set | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| Dawn (06:00) | action | menu.rs:9822 → menu.rs:12475 | none (menu value only) | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| Noon (12:00) | action | menu.rs:9823 → menu.rs:12475 | none (menu value only) | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| Vice Sunset (18:45) | action | menu.rs:9824 → menu.rs:12475 | none (menu value only) | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| Midnight (00:00) | action | menu.rs:9825 → menu.rs:12475 | none (menu value only) | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| *Native Engine Time Scale (Slow-Mo / Fast-Mo)* | section | menu.rs:9827 | | | |
| World Time Scale | slider | menu.rs:9828 → menu.rs:16848 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | duplicate | Same action as Player > First-Person & Camera > "World Time Scale" (menu.rs:7952). |
| 0.25x Bullet Time | action | menu.rs:9835 → menu.rs:16854 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | duplicate | Same action as Player > First-Person & Camera > "0.25x Bullet Time" (menu.rs:7959). |
| 0.50x Cinematic Slow-Mo | action | menu.rs:9836 → menu.rs:16854 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | duplicate | Same action as Player > First-Person & Camera > "0.50x Cinematic Slow-Mo" (menu.rs:7960). |
| 1.00x Normal Speed (Reset) | action | menu.rs:9837 → menu.rs:16854 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | duplicate | Same action as Player > First-Person & Camera > "1.00x Normal Speed (Reset)" (menu.rs:7961). |
| 1.50x Fast-Mo | action | menu.rs:9838 → menu.rs:16854 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| 2.00x Turbo Speed | action | menu.rs:9839 → menu.rs:16854 → hook.rs:9170 `SetTimeScale` | 3: `world_set_wind_or_scale`, `fw_timer_time_scale`, `time_scale_max_mode`; all set | duplicate | Same action as Player > First-Person & Camera > "2.00x Fast-Mo Turbo" (menu.rs:7962). |
| *Game Speed* | section | menu.rs:9841 | | | |
| Game Speed | slider | menu.rs:9842 → menu.rs:12514 | none (menu value only) | likely broken | Writes `BRIDGE.timescale_bits` / bullet-time values; only `lib.rs:2186 timescale_engaged` and `lib.rs:2191 live_timescale` read them and nothing calls those. No QPC hook exists in the proxy. |
| Bullet Time On Aim | toggle | menu.rs:9843 → menu.rs:12519 | none (menu value only) | likely broken | Writes `BRIDGE.timescale_bits` / bullet-time values; only `lib.rs:2186 timescale_engaged` and `lib.rs:2191 live_timescale` read them and nothing calls those. No QPC hook exists in the proxy. |
| Bullet Time Scale | slider | menu.rs:9844 → menu.rs:12534 | none (menu value only) | likely broken | Writes `BRIDGE.timescale_bits` / bullet-time values; only `lib.rs:2186 timescale_engaged` and `lib.rs:2191 live_timescale` read them and nothing calls those. No QPC hook exists in the proxy. |
| Reset Game Speed | action | menu.rs:9845 → menu.rs:12540 | none (menu value only) | likely broken | Writes `BRIDGE.timescale_bits` / bullet-time values; only `lib.rs:2186 timescale_engaged` and `lib.rs:2191 live_timescale` read them and nothing calls those. No QPC hook exists in the proxy. |
| *Clock HUD* | section | menu.rs:9847 | | | |
| Display Clock | toggle | menu.rs:9848 → menu.rs:12852 | none (menu value only) | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |
| 24-Hour Format | toggle | menu.rs:9849 → menu.rs:12875 | none (menu value only) | confirmed-working | In the time menu the person confirmed works; this exact row was not singled out. |

## World
`SubmenuId::MiscOptions`, built at `src/menu.rs:10300`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| (generated) ml_lbl | menu | menu.rs:10306 | - | likely works | Opens submenu `MissionLauncher` (listed below). |
| *Clear Area* | section | menu.rs:10307 | | | |
| Clear Nearby Vehicles (80m) | action | menu.rs:10308 → menu.rs:12679 → hook.rs:8303 `ClearArea` | 14: `current_vehicle`, `destroy_entity`, `local_player_ped` +10; all set | likely works | Wired: sends `ClearArea`. Not confirmed in game. |
| Clear Nearby Peds (80m) | action | menu.rs:10309 → menu.rs:12684 → hook.rs:8303 `ClearArea` | 14: `current_vehicle`, `destroy_entity`, `local_player_ped` +10; all set | likely works | Wired: sends `ClearArea`. Not confirmed in game. |
| Clear Nearby Props (50m) | action | menu.rs:10310 → menu.rs:12689 → hook.rs:8303 `ClearArea` | 14: `current_vehicle`, `destroy_entity`, `local_player_ped` +10; all set | likely works | Wired: sends `ClearArea`. Not confirmed in game. |
| Clear Everything Nearby | action | menu.rs:10311 → menu.rs:12694 → hook.rs:8303 `ClearArea` | 14: `current_vehicle`, `destroy_entity`, `local_player_ped` +10; all set | likely works | Wired: sends `ClearArea`. Not confirmed in game. |
| *Population* | section | menu.rs:10312 | | | |
| Ped Density | slider | menu.rs:10313 → menu.rs:13512 → hook.rs:8159 `SetPedDensity` → tick hook.rs:7350 `LOOP_EX_DISABLE_NPCS` | 20: `current_vehicle`, `destroy_entity`, `local_player_ped` +16; all set | duplicate | Same action as Player > Peds, Pets & Bodyguards > "Ped Density Multiplier" (menu.rs:7714). |
| Traffic Density | slider | menu.rs:10314 → menu.rs:13527 → hook.rs:8164 `SetVehDensity` → tick hook.rs:7356 `LOOP_EX_DISABLE_TRAFFIC` | 16: `current_vehicle`, `destroy_entity`, `local_player_ped` +12; all set | likely works | Wired: sends `SetVehDensity`; turns on tick loop `LOOP_EX_DISABLE_TRAFFIC`. Not confirmed in game. |
| No Pedestrians | toggle | menu.rs:10315 → menu.rs:16421 → hook.rs:8159 `SetPedDensity` → tick hook.rs:7350 `LOOP_EX_DISABLE_NPCS` | 20: `current_vehicle`, `destroy_entity`, `local_player_ped` +16; all set | duplicate | Same action as Player > Peds, Pets & Bodyguards > "Disable All NPCs (Ghost Town)" (menu.rs:7713). |
| No Traffic | toggle | menu.rs:10316 → menu.rs:16444 → hook.rs:8164 `SetVehDensity` → tick hook.rs:7356 `LOOP_EX_DISABLE_TRAFFIC` | 16: `current_vehicle`, `destroy_entity`, `local_player_ped` +12; all set | likely works | Wired: sends `SetVehDensity`; turns on tick loop `LOOP_EX_DISABLE_TRAFFIC`. Not confirmed in game. |
| *Freeze* | section | menu.rs:10317 | | | |
| Freeze World (Photo Mode) | toggle | menu.rs:10318 → menu.rs:18121 → tick hook.rs:7335 `LOOP_EX_FREEZE_WORLD` | set in shared tick code after the loop check | duplicate | Same action as Player > First-Person & Camera > "Freeze World" (menu.rs:7924). |
| Freeze Nearby Vehicles | action | menu.rs:10319 → menu.rs:13957 → hook.rs:8405 `FreezeNearbyVehicles` | 13: `current_vehicle`, `phys_freeze`, `phys_unfreeze` +9; all set | likely works | Wired: sends `FreezeNearbyVehicles`. Not confirmed in game. |
| Unfreeze Nearby Vehicles | action | menu.rs:10320 → menu.rs:13957 → hook.rs:8405 `FreezeNearbyVehicles` | 13: `current_vehicle`, `phys_freeze`, `phys_unfreeze` +9; all set | likely works | Wired: sends `FreezeNearbyVehicles`. Not confirmed in game. |
| Freeze Nearby Peds | action | menu.rs:10321 → menu.rs:13962 → hook.rs:8408 `FreezeNearbyPeds` | 12: `phys_freeze`, `phys_unfreeze`, `local_player_ped` +8; all set | likely works | Wired: sends `FreezeNearbyPeds`. Not confirmed in game. |
| Unfreeze Nearby Peds | action | menu.rs:10322 → menu.rs:13962 → hook.rs:8408 `FreezeNearbyPeds` | 12: `phys_freeze`, `phys_unfreeze`, `local_player_ped` +8; all set | likely works | Wired: sends `FreezeNearbyPeds`. Not confirmed in game. |
| *Gravity* | section | menu.rs:10323 | | | |
| World Gravity | slider | menu.rs:10324 → menu.rs:12661 → hook.rs:8300 `SetWorldGravity` | 2: `set_world_gravity`, `world_gravity_scale`; all set | likely works | Wired: sends `SetWorldGravity`. Not confirmed in game. |
| Moon Gravity (0.25x) | toggle | menu.rs:10325 → menu.rs:12646 → hook.rs:8300 `SetWorldGravity` | 2: `set_world_gravity`, `world_gravity_scale`; all set | likely works | Wired: sends `SetWorldGravity`. Not confirmed in game. |
| Reset Gravity | action | menu.rs:10326 → menu.rs:12670 → hook.rs:8300 `SetWorldGravity` | 2: `set_world_gravity`, `world_gravity_scale`; all set | likely works | Wired: sends `SetWorldGravity`. Not confirmed in game. |

### World > Mission Launcher
`SubmenuId::MissionLauncher`, built at `src/menu.rs:9290`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Active Mission Controls (Live Pause Channel)* | section | menu.rs:9319 | | | |
| Skip Current Mission Stage / Checkpoint | action | menu.rs:9320 → menu.rs:15920 → hook.rs:9070 `DispatchPauseMenuMissionAction` | 11: `dispatch_ui_script_event`, `get_active_mission_hash`, `g_ui_script_event_mgr` +8; all set | likely works | Wired: sends `DispatchPauseMenuMissionAction`. Not confirmed in game. |
| Restart Current Mission Stage | action | menu.rs:9326 → menu.rs:15920 → hook.rs:9070 `DispatchPauseMenuMissionAction` | 11: `dispatch_ui_script_event`, `get_active_mission_hash`, `g_ui_script_event_mgr` +8; all set | likely works | Wired: sends `DispatchPauseMenuMissionAction`. Not confirmed in game. |
| Restart Current Mission | action | menu.rs:9332 → menu.rs:15920 → hook.rs:9070 `DispatchPauseMenuMissionAction` | 11: `dispatch_ui_script_event`, `get_active_mission_hash`, `g_ui_script_event_mgr` +8; all set | likely works | Wired: sends `DispatchPauseMenuMissionAction`. Not confirmed in game. |
| Quit Active Mission (Clean Exit) | action | menu.rs:9338 → menu.rs:15920 → hook.rs:9070 `DispatchPauseMenuMissionAction` | 11: `dispatch_ui_script_event`, `get_active_mission_hash`, `g_ui_script_event_mgr` +8; all set | likely works | Wired: sends `DispatchPauseMenuMissionAction`. Not confirmed in game. |
| UI Event Channels | info | menu.rs:9344 | - | likely works | Read-only status line (no action). |
| *Mission Control (Async)* | section | menu.rs:9355 | | | |
| Mission Status | info | menu.rs:9356 | - | likely works | Read-only status line (no action). |
| Thread / Launched / Aborted | info | menu.rs:9362 | - | likely works | Read-only status line (no action). |
| Story Recap / Standalone Scripts | info | menu.rs:9372 | - | likely works | Read-only status line (no action). |
| Launch Next Shuffled Mission (Bag: …/…) | action | menu.rs:9379 → menu.rs:15478 → hook.rs:9010 `LaunchMissionScript` | 25: `get_active_mission_hash`, `scr_gc_scope_enter`, `scr_gc_scope_exit` +22; all set | likely works | Wired: sends `LaunchMissionScript`. Not confirmed in game. |
| Abort / Terminate Active Launched Mission | action | menu.rs:9385 → menu.rs:15526 → hook.rs:9013 `AbortLaunchedMission` | 21: `close_uiapp_by_hash`, `dispatch_ui_script_event`, `get_active_mission_hash` +18; all set | likely works | Wired: sends `AbortLaunchedMission`. Not confirmed in game. |
| Refresh Mission Status | action | menu.rs:9391 → menu.rs:15537 → hook.rs:9016 `PollMissionActiveStatus` | 1: `get_active_mission_hash`; all set | likely works | Wired: sends `PollMissionActiveStatus`. Not confirmed in game. |
| Dump Script Store Diagnostics | action | menu.rs:9397 → menu.rs:15554 → hook.rs:9019 `DumpScriptStoreDiag` | 18: `get_active_mission_hash`, `g_scr_threads`, `g_script_store_alloc_bitset` +15; all set | likely works | Wired: sends `DumpScriptStoreDiag`. Not confirmed in game. |
| Store / UI Replay | info | menu.rs:9404 | - | likely works | Read-only status line (no action). |
| *Filter & Search* | section | menu.rs:9414 | | | |
| Chapter Filter | slider | menu.rs:9415 → menu.rs:15428 | none (menu value only) | likely works | Wired: stores a menu value (`mission_chapter_idx`) used by the next action. Not confirmed in game. |
| (generated) search_lbl | action | menu.rs:9427 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| Clear Mission Search | action | menu.rs:9434 → menu.rs:15437 | none (menu value only) | likely works | Wired: stores a menu value (`current_op`) used by the next action. Not confirmed in game. |
| *Missions (… / …)* | section | menu.rs:9441 | | | |
| No Missions Loaded | info | menu.rs:9447 | - | likely works | Read-only status line (no action). |
| No Matching Missions | info | menu.rs:9454 | - | likely works | Read-only status line (no action). |
| […] … | action | menu.rs:9468 → menu.rs:15443 → hook.rs:9010 `LaunchMissionScript` | 25: `get_active_mission_hash`, `scr_gc_scope_enter`, `scr_gc_scope_exit` +22; all set | likely works | Wired: sends `LaunchMissionScript`. Not confirmed in game. |

## Object Spooner
`SubmenuId::ObjectSpooner`, built at `src/menu.rs:9852`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Spooner Mode | toggle | menu.rs:9857 → menu.rs:12548 → tick hook.rs:6499 `LOOP_SPOONER_MODE` | 13: `entity_ph_inst`, `entity_type`, `commit_phys_sync` +10; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Spooner Free-Cam Fly | toggle | menu.rs:9858 → menu.rs:11397 → hook.rs:8158 `SetEntityFrozen` → tick hook.rs:4766 `LOOP_EX_DETACHED_CAM` | 4: `current_vehicle`, `phys_freeze`, `phys_unfreeze` +1; all set | duplicate | Same action as Player > "No-Clip" (menu.rs:5826). |
| Entity Database (… Tracked) | menu | menu.rs:9859 | - | confirmed-working | Opens the Object Spooner menu (`SpoonerDatabase`), which the person confirmed works. |
| Saved Spooner Scenes | menu | menu.rs:9865 | - | confirmed-working | Opens the Object Spooner menu (`SpoonerScenes`), which the person confirmed works. |
| Stunt Maps & Builds (…) | menu | menu.rs:9866 | - | confirmed-working | Opens the Object Spooner menu (`SpoonerMaps`), which the person confirmed works. |
| Spooner Settings | menu | menu.rs:9872 | - | confirmed-working | Opens the Object Spooner menu (`SpoonerSettings`), which the person confirmed works. |
| (generated) scan_p_lbl | action | menu.rs:9878 → menu.rs:12564 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| (generated) psearch_lbl | action | menu.rs:9884 → menu.rs:11037 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Clear Prop Search | action | menu.rs:9886 → menu.rs:12569 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Input Prop Hash64... | action | menu.rs:9888 → menu.rs:11037 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Grab Aimed Entity (Crosshair Ray) | action | menu.rs:9889 → menu.rs:12743 → hook.rs:8488 `SpoonerGrabAimed` | 14: `cam_mat_base`, `current_vehicle`, `local_player_ped` +10; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Grab Nearest World Prop | action | menu.rs:9890 → menu.rs:12736 → hook.rs:8289 `SpoonerGrabNearest` | 10: `local_player_ped`, `object_pool`, `ped_forward_vec` +6; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Add Current/Last Vehicle to Spooner | action | menu.rs:9891 → menu.rs:12574 → hook.rs:8435 `SpoonerTrackLastVehicle` | 7: `current_vehicle`, `ped_pos_packed`, `pool_elem_size` +3; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| *Selected Entity Controls (3D)* | section | menu.rs:9892 | | | |
| Selected Entity | slider | menu.rs:9898 → menu.rs:12750 → hook.rs:8288 `SpoonerSelectDelta` | 1: `ped_pos_packed`; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Move X (East/West) | slider | menu.rs:9899 → menu.rs:12753 → hook.rs:8290 `SpoonerNudge` | 11: `entity_ph_inst`, `entity_type`, `commit_phys_sync` +8; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Move Y (North/South) | slider | menu.rs:9900 → menu.rs:12756 → hook.rs:8290 `SpoonerNudge` | 11: `entity_ph_inst`, `entity_type`, `commit_phys_sync` +8; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Move Z (Height) | slider | menu.rs:9901 → menu.rs:12759 → hook.rs:8290 `SpoonerNudge` | 11: `entity_ph_inst`, `entity_type`, `commit_phys_sync` +8; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Rotate Yaw | slider | menu.rs:9902 → menu.rs:12762 → hook.rs:8290 `SpoonerNudge` | 11: `entity_ph_inst`, `entity_type`, `commit_phys_sync` +8; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Rotate Pitch | slider | menu.rs:9903 → menu.rs:12579 → hook.rs:8428 `SpoonerRotate3D` | 9: `entity_ph_inst`, `commit_phys_sync`, `get_phys_sync_comp` +6; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Rotate Roll | slider | menu.rs:9904 → menu.rs:12586 → hook.rs:8428 `SpoonerRotate3D` | 9: `entity_ph_inst`, `commit_phys_sync`, `get_phys_sync_comp` +6; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Clone Selected Entity | action | menu.rs:9905 → menu.rs:12593 → hook.rs:8433 `SpoonerCloneSelected` | 162: `add_item_reason`, `cam_mat_base`, `cheat_vehicle_handle` +158; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Attach Target (Menya-Car) | slider | menu.rs:9908 → menu.rs:14134 → hook.rs:8591 `SpoonerSetAttachTarget` | 1: `ped_pos_packed`; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Attach Bone Preset | slider | menu.rs:9909 → menu.rs:16548 → hook.rs:8706 `SpoonerSetAttachBone` | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Attach Lock Active | toggle | menu.rs:9910 → menu.rs:12598 → hook.rs:8434 `SpoonerToggleAttachPlayer` | 1: `ped_pos_packed`; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Native Engine Attach -> Player | action | menu.rs:9911 → menu.rs:17086 → hook.rs:9231 `SpoonerNativeAttachSelected` | 11: `current_vehicle`, `attach_entity_to_entity`, `get_script_handle_for_entity` +7; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Native Engine Attach -> Vehicle | action | menu.rs:9912 → menu.rs:17098 → hook.rs:9231 `SpoonerNativeAttachSelected` | 11: `current_vehicle`, `attach_entity_to_entity`, `get_script_handle_for_entity` +7; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Quick Preset: Ramp Bumper (Vehicle) | action | menu.rs:9913 → menu.rs:17192 → hook.rs:9237 `SpoonerQuickAttachPreset` | 12: `current_vehicle`, `attach_entity_to_entity`, `get_script_handle_for_entity` +8; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Quick Preset: Roof Mount (Vehicle) | action | menu.rs:9914 → menu.rs:17192 → hook.rs:9237 `SpoonerQuickAttachPreset` | 12: `current_vehicle`, `attach_entity_to_entity`, `get_script_handle_for_entity` +8; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Quick Preset: Player Hat / Head | action | menu.rs:9915 → menu.rs:17192 → hook.rs:9237 `SpoonerQuickAttachPreset` | 12: `current_vehicle`, `attach_entity_to_entity`, `get_script_handle_for_entity` +8; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Quick Preset: Player Carry Ahead | action | menu.rs:9916 → menu.rs:17192 → hook.rs:9237 `SpoonerQuickAttachPreset` | 12: `current_vehicle`, `attach_entity_to_entity`, `get_script_handle_for_entity` +8; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Native Engine Detach Selected | action | menu.rs:9917 → menu.rs:17110 → hook.rs:9234 `SpoonerNativeDetachSelected` | 9: `detach_entity`, `get_script_handle_for_entity`, `object_pool` +5; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Detach All Attached Entities | action | menu.rs:9918 → menu.rs:17202 → hook.rs:9240 `SpoonerDetachAll` | 10: `detach_entity`, `get_script_handle_for_entity`, `object_pool` +6; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Attach Offset X (Side) | slider | menu.rs:9919 → menu.rs:14008 → hook.rs:8424 `SpoonerAdjustAttachOffset` | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Attach Offset Y (Ahead) | slider | menu.rs:9920 → menu.rs:14011 → hook.rs:8424 `SpoonerAdjustAttachOffset` | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Attach Offset Z (Height) | slider | menu.rs:9921 → menu.rs:14014 → hook.rs:8424 `SpoonerAdjustAttachOffset` | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Attach Pitch | slider | menu.rs:9922 → menu.rs:14141 → hook.rs:8594 `SpoonerAdjustAttachRot` | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Attach Roll | slider | menu.rs:9923 → menu.rs:14144 → hook.rs:8594 `SpoonerAdjustAttachRot` | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Attach Yaw | slider | menu.rs:9924 → menu.rs:14147 → hook.rs:8594 `SpoonerAdjustAttachRot` | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Reset Attach Transform | action | menu.rs:9925 → menu.rs:14150 → hook.rs:8601 `SpoonerResetAttachTransform` | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Selected Opacity (Alpha) | slider | menu.rs:9926 → menu.rs:16555 → hook.rs:8709 `SpoonerSetSelectedAlpha` | 2: `reset_entity_alpha`, `set_entity_alpha`; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Selected Entity Scale | slider | menu.rs:9927 → menu.rs:16559 → hook.rs:8712 `SpoonerSetSelectedScale` | 4: `ped_forward_vec`, `ped_pos_packed`, `ped_right_vec` +1; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Selected Entity Collision | toggle | menu.rs:9928 → menu.rs:16564 → hook.rs:8715 `SpoonerToggleSelectedCollision` | 2: `phys_freeze`, `phys_unfreeze`; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Ped Task Sequence Runner | slider | menu.rs:9929 → menu.rs:16578 → hook.rs:8721 `SpoonerStartPedTaskSequence` | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| *Teleporter Portal Pair (…/2)* | section | menu.rs:9930 | | | |
| Drop Portal A Here | action | menu.rs:9931 → menu.rs:16568 → hook.rs:8718 `SpoonerDropPortal` | 5: `local_player_ped`, `ped_forward_vec`, `ped_pos_packed` +2; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Drop Portal B Here | action | menu.rs:9932 → menu.rs:16568 → hook.rs:8718 `SpoonerDropPortal` | 5: `local_player_ped`, `ped_forward_vec`, `ped_pos_packed` +2; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Clear Teleporter Portals | action | menu.rs:9933 → menu.rs:16568 → hook.rs:8718 `SpoonerDropPortal` | 5: `local_player_ped`, `ped_forward_vec`, `ped_pos_packed` +2; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| *Entity State & Cleanup* | section | menu.rs:9934 | | | |
| Freeze Selected Entity | toggle | menu.rs:9935 → menu.rs:12765 → hook.rs:8296 `SpoonerToggleFreeze` | 3: `phys_freeze`, `phys_unfreeze`, `ped_pos_packed`; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Invincible Selected Entity | toggle | menu.rs:9936 → menu.rs:12768 → hook.rs:8297 `SpoonerToggleGod` | 6: `get_damage_proof_comp`, `get_or_create_damage_proof_comp`, `set_damage_proof_comp_flag` +3; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Delete Selected Entity | action | menu.rs:9937 → menu.rs:12771 → hook.rs:8298 `SpoonerDeleteSelected` | 2: `destroy_entity`, `ped_pos_packed`; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Clear All Spawned Entities | action | menu.rs:9938 → menu.rs:12776 → hook.rs:8299 `SpoonerClearAll` | 2: `destroy_entity`, `ped_pos_packed`; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| *All Sandbox Engine Props (…)* | section | menu.rs:9941 | | | |
| (generated) p.name | action | menu.rs:9949 → menu.rs:12717 → hook.rs:8281 `SpoonerSpawnProp` | 26: `cam_mat_base`, `entity_draw_handler`, `create_object_direct` +22; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| *Quick Spawn Props (Launch Game to Scan All)* | section | menu.rs:9965 | | | |
| (generated) prop | action | menu.rs:9967 → menu.rs:12709 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |

### Object Spooner > Entity Database
`SubmenuId::SpoonerDatabase`, built at `src/menu.rs:9980`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Selected Entity Quick Actions* | section | menu.rs:9983 | | | |
| Active Selection | info | menu.rs:9989 | - | likely works | Read-only status line (no action). |
| Teleport To Selected Entity | action | menu.rs:9990 → menu.rs:13980 → hook.rs:8418 `SpoonerTeleportToSelected` | 12: `entity_ph_inst`, `entity_type`, `commit_phys_sync` +9; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Bring Selected Entity Here | action | menu.rs:9991 → menu.rs:13985 → hook.rs:8419 `SpoonerBringSelected` | 12: `entity_ph_inst`, `entity_type`, `commit_phys_sync` +9; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Task Ped: Make Armed Defender | action | menu.rs:9992 → menu.rs:13990 → hook.rs:8420 `SpoonerTaskSelectedPed` | 66: `add_item_reason`, `current_vehicle`, `default_slot_hash` +62; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Task Ped: Make Armed Attacker | action | menu.rs:9993 → menu.rs:13990 → hook.rs:8420 `SpoonerTaskSelectedPed` | 66: `add_item_reason`, `current_vehicle`, `default_slot_hash` +62; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Task Ped: Hands Up (Surrender) | action | menu.rs:9994 → menu.rs:13990 → hook.rs:8420 `SpoonerTaskSelectedPed` | 66: `add_item_reason`, `current_vehicle`, `default_slot_hash` +62; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Task Ped: Use Nearest Scenario | action | menu.rs:9995 → menu.rs:13990 → hook.rs:8420 `SpoonerTaskSelectedPed` | 66: `add_item_reason`, `current_vehicle`, `default_slot_hash` +62; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Task Ped: Drive Car (Wander) | action | menu.rs:9996 → menu.rs:13990 → hook.rs:8420 `SpoonerTaskSelectedPed` | 66: `add_item_reason`, `current_vehicle`, `default_slot_hash` +62; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Task Ped: Chase Me In Vehicle | action | menu.rs:9997 → menu.rs:13990 → hook.rs:8420 `SpoonerTaskSelectedPed` | 66: `add_item_reason`, `current_vehicle`, `default_slot_hash` +62; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Task Ped: Clear All Tasks | action | menu.rs:9998 → menu.rs:13990 → hook.rs:8420 `SpoonerTaskSelectedPed` | 66: `add_item_reason`, `current_vehicle`, `default_slot_hash` +62; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Clone Selected Entity | action | menu.rs:9999 → menu.rs:12593 → hook.rs:8433 `SpoonerCloneSelected` | 162: `add_item_reason`, `cam_mat_base`, `cheat_vehicle_handle` +158; all set | duplicate | Same action as Object Spooner > "Clone Selected Entity" (menu.rs:9905). |
| Freeze Selected Entity | toggle | menu.rs:10000 → menu.rs:12765 → hook.rs:8296 `SpoonerToggleFreeze` | 3: `phys_freeze`, `phys_unfreeze`, `ped_pos_packed`; all set | duplicate | Same action as Object Spooner > "Freeze Selected Entity" (menu.rs:9935). |
| Invincible Selected Entity | toggle | menu.rs:10001 → menu.rs:12768 → hook.rs:8297 `SpoonerToggleGod` | 6: `get_damage_proof_comp`, `get_or_create_damage_proof_comp`, `set_damage_proof_comp_flag` +3; all set | duplicate | Same action as Object Spooner > "Invincible Selected Entity" (menu.rs:9936). |
| Delete Selected Entity | action | menu.rs:10002 → menu.rs:12771 → hook.rs:8298 `SpoonerDeleteSelected` | 2: `destroy_entity`, `ped_pos_packed`; all set | duplicate | Same action as Object Spooner > "Delete Selected Entity" (menu.rs:9937). |
| *Tracked Entities (…)* | section | menu.rs:10003 | | | |
| Database Empty | info | menu.rs:10005 | - | likely works | Read-only status line (no action). |
| #… […] 0x… (…) | pick | menu.rs:10019 → menu.rs:13977 → hook.rs:8417 `SpoonerSelectIndex` | 1: `ped_pos_packed`; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |

### Object Spooner > Saved Spooner Scenes
`SubmenuId::SpoonerScenes`, built at `src/menu.rs:10036`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Save Current Spooner Scene... | action | menu.rs:10037 → menu.rs:11037 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| *Saved Scenes (…)* | section | menu.rs:10038 | | | |
| No Saved Scenes Yet | info | menu.rs:10040 | - | likely works | Read-only status line (no action). |
| (generated) name | action | menu.rs:10043 → menu.rs:12602 → hook.rs:8343 `SpawnPed` | 162: `add_item_reason`, `cam_mat_base`, `cheat_vehicle_handle` +158; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |

### Object Spooner > Stunt Maps & Builds
`SubmenuId::SpoonerMaps`, built at `src/menu.rs:10053`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Save Current Stunt Map... (Maps/*.json) | action | menu.rs:10054 → menu.rs:11037 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Delete Mode (Select To Remove) | toggle | menu.rs:10060 → menu.rs:17121 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| *Saved Stunt Maps (…)* | section | menu.rs:10067 | | | |
| No Saved Maps Yet | info | menu.rs:10072 | - | likely works | Read-only status line (no action). |
| (generated) lbl | action | menu.rs:10093 → menu.rs:17124 → hook.rs:8343 `SpawnPed` | 162: `add_item_reason`, `cam_mat_base`, `cheat_vehicle_handle` +158; all set | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. In Delete Mode the same row runs `DeleteSpoonerMap` instead. |

### Object Spooner > Spooner Settings
`SubmenuId::SpoonerSettings`, built at `src/menu.rs:10030`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Spawn Dynamic Props | toggle | menu.rs:10031 → menu.rs:12781 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Spawn Invincible Entities | toggle | menu.rs:10032 → menu.rs:12782 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |
| Show Bounding Box | toggle | menu.rs:10033 → menu.rs:12783 | none (menu value only) | confirmed-working | In the Object Spooner menu the person confirmed works; this exact row was not singled out. |

## Fun & Chaos
`SubmenuId::FunChaos`, built at `src/menu.rs:10329`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Rainbomizer | menu | menu.rs:10330 | - | confirmed-working | Opens the fun modes menu (`Rainbomizer`), which the person confirmed works. |
| Zombie Apocalypse | menu | menu.rs:10331 | - | confirmed-working | Opens the fun modes menu (`ZombieApocalypse`), which the person confirmed works. |
| Chaos Randomizer | menu | menu.rs:10332 | - | confirmed-working | Opens the fun modes menu (`ChaosRandomizer`), which the person confirmed works. |
| *Explosions & Launching* | section | menu.rs:10333 | | | |
| Orbital Strike At Crosshair | action | menu.rs:10334 → menu.rs:18117 → hook.rs:8763 `OrbitalStrikeAtCrosshair` | 16: `cam_mat_base`, `current_vehicle`, `add_explosion` +12; all set | duplicate | Same action as Player > "Orbital Strike At Crosshair" (menu.rs:5830). |
| Launch Looked-At Car | action | menu.rs:10335 → menu.rs:18079 → hook.rs:8758 `LaunchLookedAtVehicle` | 21: `cam_mat_base`, `current_vehicle`, `entity_ph_inst` +17; all set | duplicate | Same action as Vehicles > "Launch Looked-At Car" (menu.rs:8047). |
| Explode Looked-At Car | action | menu.rs:10336 → menu.rs:18083 → hook.rs:8759 `ExplodeLookedAtVehicle` | 21: `cam_mat_base`, `current_vehicle`, `entity_ph_inst` +17; all set | duplicate | Same action as Vehicles > "Explode Looked-At Car" (menu.rs:8048). |
| Explode Nearby Vehicles | action | menu.rs:10337 → menu.rs:12699 → hook.rs:8309 `ExplodeNearbyVehicles` | 14: `current_vehicle`, `add_explosion`, `add_explosion_native` +10; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Launch Nearby Vehicles | action | menu.rs:10338 → menu.rs:13967 → hook.rs:8411 `LaunchNearbyVehicles` | 14: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +10; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Launch Nearby Peds | action | menu.rs:10339 → menu.rs:12704 → hook.rs:8312 `LaunchNearbyPeds` | 13: `entity_ph_inst`, `set_entity_velocity`, `local_player_ped` +9; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Shockwave | action | menu.rs:10340 → menu.rs:13947 → hook.rs:8402 `ForcePushShockwave` | 15: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +11; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Explosion Ahead | action | menu.rs:10341 → menu.rs:12784 → hook.rs:8268 `SpawnExplosionAhead` | 8: `add_explosion`, `add_explosion_native`, `expl_substruct_ctor` +5; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Meteor Shower | toggle | menu.rs:10342 → menu.rs:13557 → tick hook.rs:6275 `LOOP_METEOR_SHOWER` | set in shared tick code after the loop check | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Black Hole | toggle | menu.rs:10343 → menu.rs:13952 → tick hook.rs:6493 `LOOP_BLACK_HOLE` | 15: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +11; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| *Traffic & People* | section | menu.rs:10344 | | | |
| Aggressive Traffic | toggle | menu.rs:10345 → menu.rs:18064 → tick hook.rs:7496 `LOOP_EX_MAYHEM_TRAFFIC` | 14: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +10; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Anti-Gravity Traffic | toggle | menu.rs:10346 → menu.rs:14124 → tick hook.rs:6507 `LOOP_ANTI_GRAV_TRAFFIC` | 14: `current_vehicle`, `entity_ph_inst`, `set_entity_velocity` +10; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Rainbow Traffic | toggle | menu.rs:10347 → menu.rs:14129 → tick hook.rs:6510 `LOOP_RAINBOW_TRAFFIC` | 26: `current_vehicle`, `game_heap_free`, `get_script_handle_for_entity` +22; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Jump-Around (Your Car) | toggle | menu.rs:10348 → menu.rs:13542 → tick hook.rs:6625 `LOOP_JUMP_AROUND` | 12: `current_vehicle`, `entity_ph_inst`, `entity_type` +9; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Ped Riot | toggle | menu.rs:10349 → menu.rs:13875 → tick hook.rs:6669 `LOOP_PED_RIOT` | 16: `get_ped_config_flags_comp`, `get_script_handle_for_entity`, `task_combat_ped` +12; all set | duplicate | Same action as Player > Peds, Pets & Bodyguards > "Ped Riot Mode (All Brawl)" (menu.rs:7771). |
| Nearby Peds Surrender | action | menu.rs:10350 → menu.rs:13972 → hook.rs:8414 `MakeNearbyPedsSurrender` | 15: `get_script_handle_for_entity`, `is_clip_dict_loaded`, `request_clip_dict_by_hash` +11; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Strip Nearby Peds | action | menu.rs:10351 → menu.rs:14285 → hook.rs:8835 `StripNearbyNpcsClothes` | 19: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +15; all set | duplicate | Same action as Player > Skin / Model Changer > Current Skin Outfits & Clothing > "Strip Clothes (Nearby World NPCs)" (menu.rs:6162). |
| Keep Stripping Nearby Peds | toggle | menu.rs:10352 → menu.rs:14296 → tick hook.rs:7386 `LOOP_EX_STRIP_WORLD_NPCS` | 19: `check_ped_has_metaped`, `get_metaped_type`, `get_ped_inventory` +15; all set | duplicate | Same action as Player > Skin / Model Changer > Current Skin Outfits & Clothing > "Continuous Strip World NPCs" (menu.rs:6168). |

### Fun & Chaos > Rainbomizer
`SubmenuId::Rainbomizer`, built at `src/menu.rs:10098`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *TRUE Rainbomizer (Zero-RAM, Mission-Safe)* | section | menu.rs:10100 | | | |
| Traffic Hooks / Loaded Pool / Swaps | info | menu.rs:10101 | - | likely works | Read-only status line (no action). |
| Ped Hooks / Loaded Pool / Swaps | info | menu.rs:10110 | - | likely works | Read-only status line (no action). |
| Wild Pre-Streamer / In-Place Swaps | info | menu.rs:10119 | - | likely works | Read-only status line (no action). |
| Ambient Traffic Vehicle Rainbomizer | toggle | menu.rs:10128 → menu.rs:17277 → hook.rs:9243 `SetRainbomizerTraffic` | 18: `is_model_loaded_by_id`, `release_model_request`, `model_info_array` +15; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Traffic Chaos: Include Boats & Aircraft | toggle | menu.rs:10135 → menu.rs:17295 → hook.rs:9243 `SetRainbomizerTraffic` | 18: `is_model_loaded_by_id`, `release_model_request`, `model_info_array` +15; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Ambient Ped & Driver Rainbomizer | toggle | menu.rs:10142 → menu.rs:17304 → hook.rs:9249 `SetRainbomizerPeds` | 16: `is_model_loaded_by_id`, `release_model_request`, `model_info_array` +13; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Street Peds: Include Animals | toggle | menu.rs:10149 → menu.rs:17322 → hook.rs:9249 `SetRainbomizerPeds` | 16: `is_model_loaded_by_id`, `release_model_request`, `model_info_array` +13; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Randomize Ambient Traffic Colors | toggle | menu.rs:10156 → menu.rs:17331 → hook.rs:9255 `SetRainbomizerTrafficColors` | none (menu value only) | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| In-Place World Swap (Continuous) | toggle | menu.rs:10163 → menu.rs:17380 → hook.rs:9263 `SetRainbomizerInPlace` | none (menu value only) | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Randomize Current Street Now | action | menu.rs:10170 → menu.rs:17399 → hook.rs:9271 `RainbomizerSwapStreetNow` | 101: `cam_mat_base`, `cheat_vehicle_handle`, `current_vehicle` +97; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Disable All & Restore Original Callsites | action | menu.rs:10176 → menu.rs:17337 → hook.rs:9263 `SetRainbomizerInPlace` | 23: `is_model_loaded_by_id`, `release_model_request`, `model_info_array` +20; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |

### Fun & Chaos > Zombie Apocalypse
`SubmenuId::ZombieApocalypse`, built at `src/menu.rs:9259`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Zombie Apocalypse Mode* | section | menu.rs:9261 | | | |
| Zombie Apocalypse Mode | toggle | menu.rs:9262 → menu.rs:14463 → tick hook.rs:7392 `LOOP_EX_ZOMBIE_MODE` | 41: `apply_ped_damage_pack`, `check_ped_has_metaped`, `get_metaped_type` +37; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Spawn Zombie Horde (5) | action | menu.rs:9269 → menu.rs:14478 → hook.rs:8853 `SpawnZombieHorde` | 13: `local_player_ped`, `ped_forward_vec`, `ped_pool` +9; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Clear Zombie Horde | action | menu.rs:9275 → menu.rs:14489 → hook.rs:8856 `ClearZombieHorde` | 6: `destroy_entity`, `ped_pool`, `pool_elem_size` +2; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| *Outbreak Status* | section | menu.rs:9281 | | | |
| Spawned Horde / Converted | info | menu.rs:9282 | - | likely works | Read-only status line (no action). |

### Fun & Chaos > Chaos Randomizer
`SubmenuId::ChaosRandomizer`, built at `src/menu.rs:9479`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *RAM-Safe Chaos Randomizer* | section | menu.rs:9487 | | | |
| Chaos Randomizer (Master Toggle) | toggle | menu.rs:9488 → menu.rs:15565 → hook.rs:9022 `SetChaosStreetIntervalTicks` → tick hook.rs:7480 `LOOP_EX_CHAOS_AUTO_MISSION` | 25: `get_active_mission_hash`, `scr_gc_scope_enter`, `scr_gc_scope_exit` +22; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| *Vehicle Chaos (Max 6 FIFO Ring)* | section | menu.rs:9495 | | | |
| Random Street Vehicles (Cars/Boats/Planes + Paint) | toggle | menu.rs:9496 → menu.rs:15600 → hook.rs:9022 `SetChaosStreetIntervalTicks` → tick hook.rs:7468 `LOOP_EX_CHAOS_STREET_VEHS` | 92: `cam_mat_base`, `cheat_vehicle_handle`, `current_vehicle` +88; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Street Vehicle Spawn Interval | slider | menu.rs:9503 → menu.rs:15617 → hook.rs:9022 `SetChaosStreetIntervalTicks` | none (menu value only) | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Spawn Chaos Street Vehicle Now | action | menu.rs:9510 → menu.rs:15628 → hook.rs:9025 `TriggerChaosStreetVehicleNow` | 87: `cam_mat_base`, `cheat_vehicle_handle`, `current_vehicle` +83; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Random Police Vehicles | toggle | menu.rs:9516 → menu.rs:15672 → tick hook.rs:7477 `LOOP_EX_CHAOS_POLICE_VEHS` | 96: `cam_mat_base`, `cheat_vehicle_handle`, `current_vehicle` +92; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Chaos-Swap Police Vehicles Now | action | menu.rs:9523 → menu.rs:15686 → hook.rs:9031 `TriggerChaosPoliceSwapNow` | 91: `cam_mat_base`, `cheat_vehicle_handle`, `current_vehicle` +87; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Clear Chaos Vehicles & Reset | action | menu.rs:9529 → menu.rs:15723 → hook.rs:9034 `ClearChaosVehicles` → tick hook.rs:7480 `LOOP_EX_CHAOS_AUTO_MISSION` | 32: `current_vehicle`, `destroy_entity`, `get_active_mission_hash` +28; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| *NPC & Mission Chaos* | section | menu.rs:9535 | | | |
| Random NPC & Cop Weapons | toggle | menu.rs:9536 → menu.rs:15643 → tick hook.rs:7474 `LOOP_EX_CHAOS_NPC_WEAPONS` | 31: `add_item_reason`, `default_slot_hash`, `check_ped_has_metaped` +27; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Arm Nearby NPCs & Cops Now | action | menu.rs:9543 → menu.rs:15657 → hook.rs:9028 `TriggerChaosNpcWeaponsNow` | 31: `add_item_reason`, `default_slot_hash`, `check_ped_has_metaped` +27; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| Auto-Shuffle Next Mission on Completion | toggle | menu.rs:9549 → menu.rs:15701 → tick hook.rs:7480 `LOOP_EX_CHAOS_AUTO_MISSION` | 25: `get_active_mission_hash`, `scr_gc_scope_enter`, `scr_gc_scope_exit` +22; all set | confirmed-working | In the fun modes menu the person confirmed works; this exact row was not singled out. |
| *RAM-Safety Telemetry* | section | menu.rs:9556 | | | |
| Chaos Vehicle Ring | info | menu.rs:9557 | - | likely works | Read-only status line (no action). |
| NPCs Armed / Police Swapped | info | menu.rs:9566 | - | likely works | Read-only status line (no action). |
| Chaos Catalog Pools | info | menu.rs:9575 | - | likely works | Read-only status line (no action). |

## Testing
`SubmenuId::Testing`, built at `src/menu.rs:10355`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Not tested yet: may not work* | section | menu.rs:10356 | | | |
| Session Info | menu | menu.rs:10357 | - | likely works | Opens submenu `Players` (listed below). |
| Online (P2P Co-Op) | menu | menu.rs:10358 | - | likely works | Opens submenu `CoopOnline` (listed below). |
| (generated) if s_cnt == 0 … else { format!("Scri | menu | menu.rs:10360 | - | likely works | Opens submenu `Scripts` (listed below). |
| (generated) if p_cnt == 0 … else { format!("Plug | menu | menu.rs:10362 | - | likely works | Opens submenu `Plugins` (listed below). |
| Screen Filters | menu | menu.rs:10363 | - | likely works | Opens submenu `VisionHax` (listed below). |
| HUD Options | menu | menu.rs:10364 | - | likely works | Opens submenu `HudOptions` (listed below). |
| Engine Tools | menu | menu.rs:10365 | - | likely works | Opens submenu `EngineTools` (listed below). |
| Water & Sea Level | menu | menu.rs:10366 | - | likely works | Opens submenu `WaterSeaLevel` (listed below). |
| Presets | menu | menu.rs:10367 | - | likely works | Opens submenu `StudioPresets` (listed below). |
| Fix World Prompts | action | menu.rs:10368 → menu.rs:12912 → hook.rs:9110 `FixWorldPrompts` → tick hook.rs:7350 `LOOP_EX_DISABLE_NPCS` | 42: `clock_pause_flag`, `current_vehicle`, `activate_protag_interactions` +38; all set | duplicate | Same action as Player > "Fix / Re-Enable World Prompts" (menu.rs:5862). |
| *Level of Detail* | section | menu.rs:10369 | | | |
| World LOD Scale | slider | menu.rs:10370 → menu.rs:16467 → hook.rs:8764 `SetLodScale` | 1: `override_lodscale_this_frame`; all set | likely works | Wired: sends `SetLodScale`. Not confirmed in game. |
| *Startup Preset* | section | menu.rs:10371 | | | |
| Save Preset for Next Start | action | menu.rs:10372 → menu.rs:12995 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Load Preset Now | action | menu.rs:10373 → menu.rs:13017 | none (menu value only) | likely works | Wired: updates menu state. Not confirmed in game. |
| Apply Preset on Start | toggle | menu.rs:10374 → menu.rs:13030 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |

### Testing > Session Info
`SubmenuId::Players`, built at `src/menu.rs:5766`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Overlay Mode | info | menu.rs:5776 | - | likely works | Read-only status line (no action). |
| Input Mode | info | menu.rs:5777 | - | likely works | Read-only status line (no action). |
| Process Image Base | info | menu.rs:5778 | - | likely works | Read-only status line (no action). |
| Presented Frames | info | menu.rs:5779 | - | likely works | Read-only status line (no action). |
| *World (rvas.json)* | section | menu.rs:5781 | | | |
| Player XYZ | info | menu.rs:5786 | - | likely works | Read-only status line (no action). |
| World Clock | info | menu.rs:5791 | - | likely works | Read-only status line (no action). |
| World Pools | info | menu.rs:5792 | - | likely works | Read-only status line (no action). |
| RVA Trainer Map | info | menu.rs:5794 | - | likely works | Read-only status line (no action). |
| Version | info | menu.rs:5795 | - | likely works | Read-only status line (no action). |

### Testing > Online (P2P Co-Op)
`SubmenuId::CoopOnline`, built at `src/menu.rs:10184`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Online* | section | menu.rs:10197 | | | |
| Status | info | menu.rs:10198 | - | likely works | Read-only status line (no action). |
| (generated) if on_server … else if st.mode == crate::co | action | menu.rs:10205 → menu.rs:17441 → hook.rs:9274 `CoopLeaveLobby` | 9: `current_vehicle`, `destroy_entity`, `local_player_ped` +5; all set | likely works | TidesTrainer.log shows a co-op session ran (server joined, 1 peer drawn, clock/weather synced). |
| Your Name: … | action | menu.rs:10212 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| *Dedicated Server* | section | menu.rs:10218 | | | |
| Join Server... | action | menu.rs:10219 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| Rejoin … | action | menu.rs:10226 → menu.rs:17409 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Start Server On This PC | action | menu.rs:10233 → menu.rs:17413 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| *Without a Server* | section | menu.rs:10242 | | | |
| Your Address | info | menu.rs:10244 | - | likely works | Read-only status line (no action). |
| Host in Your Game (port …) | action | menu.rs:10251 → menu.rs:17425 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Join a Friend's Game (…)... | action | menu.rs:10257 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| *Players & World* | section | menu.rs:10263 | | | |
| Empty World (No Traffic / NPCs) | toggle | menu.rs:10264 → menu.rs:17453 → hook.rs:8159 `SetPedDensity` → tick hook.rs:7350 `LOOP_EX_DISABLE_NPCS` | 22: `current_vehicle`, `destroy_entity`, `local_player_ped` +18; all set | likely works | Wired: sends `SetPedDensity`, `SetVehDensity`; turns on tick loop `LOOP_EX_DISABLE_NPCS`. Not confirmed in game. |
| Sync Time & Weather from Host | toggle | menu.rs:10271 → menu.rs:17482 | none (menu value only) | likely works | Wired: calls the co-op/plugin/script module. Not confirmed in game. |
| Show 3D Peer Nametags | toggle | menu.rs:10278 → menu.rs:17486 | none (menu value only) | likely works | Wired: calls the co-op/plugin/script module. Not confirmed in game. |
| Teleport to Peer | action | menu.rs:10285 → menu.rs:17490 → hook.rs:8743 `TeleportSafe` | 22: `current_vehicle`, `entity_ph_inst`, `entity_type` +18; all set | likely works | Wired: sends `TeleportSafe`. Not confirmed in game. |
| Loopback Test Peer ([::1] IPv6) | toggle | menu.rs:10291 → menu.rs:17514 → hook.rs:9277 `CoopStartLoopbackPeer` | 6: `local_player_ped`, `ped_forward_vec`, `ped_pos_packed` +3; all set | likely works | Wired: sends `CoopStartLoopbackPeer`, `CoopStopLoopbackPeer`. Not confirmed in game. |

### Testing > Scripts
`SubmenuId::Scripts`, built at `src/menu.rs:10656`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Embedded Macro Script Runner* | section | menu.rs:10659 | | | |
| Reload Scripts Folder (… Found) | action | menu.rs:10660 → menu.rs:17230 | none (menu value only) | likely works | Wired: calls the co-op/plugin/script module. Not confirmed in game. |
| Stop All Running Scripts (… Active) | action | menu.rs:10666 → menu.rs:17220 | none (menu value only) | likely works | Wired: calls the co-op/plugin/script module. Not confirmed in game. |
| *Active Running Scripts* | section | menu.rs:10673 | | | |
| (generated) truncate_menu_label(r.name | info | menu.rs:10675 | - | likely works | Read-only status line (no action). |
| *Available Scripts (…)* | section | menu.rs:10683 | | | |
| No Scripts Found | info | menu.rs:10688 | - | likely works | Read-only status line (no action). |
| (generated) truncate_menu_label(sc.name | action | menu.rs:10696 → menu.rs:17212 | none (menu value only) | likely works | Wired: calls the co-op/plugin/script module. Not confirmed in game. |

### Testing > Plugins
`SubmenuId::Plugins`, built at `src/menu.rs:10532`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Native Plugin Host (SDK v1)* | section | menu.rs:10536 | | | |
| Reload Plugins | action | menu.rs:10537 → menu.rs:12947 | none (menu value only) | likely works | Plugin loader is switched off in the installed TidesTrainer.ini (`[plugins] enabled = false`); the plugins folder holds only README.txt. |
| Unload All Plugins | action | menu.rs:10543 → menu.rs:12967 | none (menu value only) | likely works | Plugin loader is switched off in the installed ini; nothing to unload. |
| Plugins Folder | info | menu.rs:10549 | - | likely works | Read-only status line (no action). |
| *Plugin Menus (…)* | section | menu.rs:10556 | | | |
| (generated) truncate_menu_label(sub.title | menu | menu.rs:10563 | - | likely works | Opens submenu `PluginCustom` (listed below). |
| *Loaded Plugins (…)* | section | menu.rs:10571 | | | |
| No Plugins Loaded | info | menu.rs:10573 | - | likely works | Read-only status line (no action). |
| (generated) truncate_menu_label(p.name | info | menu.rs:10581 | - | likely works | Read-only status line (no action). |
| *Load Errors (…)* | section | menu.rs:10590 | | | |
| Load Error | info | menu.rs:10592 | - | likely works | Read-only status line (no action). |

### Testing > Plugins > (plugin submenu)
`SubmenuId::PluginCustom`, built at `src/menu.rs:10602`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Plugin Submenu Empty | info | menu.rs:10606 | - | likely works | Read-only status line (no action). |
| (generated) lbl | menu | menu.rs:10615 | - | likely works | Opens submenu `PluginCustom` (listed below). |
| (generated) lbl | action | menu.rs:10626 → menu.rs:12982 | none (menu value only) | likely works | Only appears when a plugin registers items; none installed and the loader is off. |
| (generated) lbl | toggle | menu.rs:10634 → menu.rs:12982 | none (menu value only) | likely works | Only appears when a plugin registers items; none installed and the loader is off. |
| (generated) lbl | slider | menu.rs:10643 → menu.rs:12982 | none (menu value only) | likely works | Only appears when a plugin registers items; none installed and the loader is off. |

### Testing > Screen Filters
`SubmenuId::VisionHax`, built at `src/menu.rs:10384`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Native Sandbox Engine Night Vision FX | toggle | menu.rs:10391 → menu.rs:16521 → hook.rs:8697 `SetNativeVisionFx` | 3: `gfx_set_nightvision_fx`, `gfx_set_thermal_fx`, `nightvision_fx_flag`; all set | duplicate | Same action as Weather > "Native Engine Night Vision FX" (menu.rs:9710). |
| Native Sandbox Engine Thermal FX | toggle | menu.rs:10392 → menu.rs:16526 → hook.rs:8697 `SetNativeVisionFx` | 3: `gfx_set_nightvision_fx`, `gfx_set_thermal_fx`, `nightvision_fx_flag`; all set | duplicate | Same action as Weather > "Native Engine Thermal FX" (menu.rs:9711). |
| Camera FOV | slider | menu.rs:10393 → menu.rs:16536 → hook.rs:8703 `SetCameraFov` → tick hook.rs:4764 `LOOP_EX_CAM_FOV_LOCK` | 4: `cam_director_ptr`, `cam_fov_deg`, `cam_manager_ptr` +1; all set | duplicate | Same action as Player > First-Person & Camera > "Camera Vertical FOV" (menu.rs:7937). |
| World LOD Scale | slider | menu.rs:10394 → menu.rs:16467 → hook.rs:8764 `SetLodScale` | 1: `override_lodscale_this_frame`; all set | duplicate | Same action as Testing > "World LOD Scale" (menu.rs:10370). |
| *D3D12 HLSL Color Grading* | section | menu.rs:10396 | | | |
| Filter Intensity | slider | menu.rs:10397 → menu.rs:12800 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Exposure (EV) | slider | menu.rs:10398 → menu.rs:12805 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Contrast | slider | menu.rs:10399 → menu.rs:12810 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Saturation | slider | menu.rs:10400 → menu.rs:12815 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Reset Color Grading | action | menu.rs:10401 → menu.rs:12820 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| *HLSL Vision Shaders* | section | menu.rs:10402 | | | |
| (generated) name | pick | menu.rs:10404 → menu.rs:12794 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |

### Testing > HUD Options
`SubmenuId::HudOptions`, built at `src/menu.rs:10414`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Display FPS Counter | toggle | menu.rs:10420 → menu.rs:12829 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Performance Profiler | toggle | menu.rs:10421 → menu.rs:12833 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Show Profiler On Screen | toggle | menu.rs:10422 → menu.rs:12840 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Display Telemetry Bar | toggle | menu.rs:10423 → menu.rs:12844 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Host PerfMon | slider | menu.rs:10425 → menu.rs:12848 | none (menu value only) | likely broken | Sets `BRIDGE.perfmon_mode`; its only reader `lib.rs:2167 perfmon_override_mode` is never called. |
| Display Clock | toggle | menu.rs:10427 → menu.rs:12852 | none (menu value only) | duplicate | Same action as Time > "Display Clock" (menu.rs:9848). |
| Analogue Clock Face | toggle | menu.rs:10428 → menu.rs:12856 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Digital Speedometer | toggle | menu.rs:10430 → menu.rs:12860 | none (menu value only) | duplicate | Same action as Vehicles > "Speedometer HUD" (menu.rs:8092). |
| Speedo Unit | slider | menu.rs:10431 → menu.rs:12864 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Compass Heading | toggle | menu.rs:10432 → menu.rs:12867 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Display Coords (XYZH) | toggle | menu.rs:10433 → menu.rs:12871 | none (menu value only) | duplicate | Same action as Teleport > "Display Coords (XYZH)" (menu.rs:8723). |
| Cinematic Bars (2.39:1) | toggle | menu.rs:10435 → menu.rs:12876 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Custom Crosshair | slider | menu.rs:10436 → menu.rs:12880 | none (menu value only) | duplicate | Same action as Weapons > "Custom Reticle" (menu.rs:9010). |
| Feed Notifications | toggle | menu.rs:10437 → menu.rs:12886 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Startup Welcome Toast | toggle | menu.rs:10438 → menu.rs:12893 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Instructional Buttons | toggle | menu.rs:10439 → menu.rs:13294 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Show Description Bar | toggle | menu.rs:10440 → menu.rs:13295 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |

### Testing > Engine Tools
`SubmenuId::EngineTools`, built at `src/menu.rs:10443`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Hot-Reload Config & RVAs (Ctrl+F7) | action | menu.rs:10448 → menu.rs:13416 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Memory Scanner | menu | menu.rs:10449 | - | likely works | Opens submenu `MemoryScanner` (listed below). |
| RVA Bridge Inspector | menu | menu.rs:10450 | - | likely works | Opens submenu `RvaInspector` (listed below). |
| Save Screenshot (PNG) | action | menu.rs:10452 → menu.rs:13396 | none (menu value only) | likely works | Wired: calls the overlay module. Not confirmed in game. |
| Capture Frame + Targets (F8) | action | menu.rs:10454 → menu.rs:13392 | none (menu value only) | likely broken | Sets `BRIDGE.capture_requested`; its only reader `lib.rs:2174 take_capture_request` is never called, so no capture happens. |
| Frame Rate Cap | slider | menu.rs:10456 → menu.rs:13411 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| *DX12 Stats* | section | menu.rs:10457 | | | |
| Frame Rate | info | menu.rs:10458 | - | likely works | Read-only status line (no action). |
| Draws / Frame | info | menu.rs:10460 | - | likely works | Read-only status line (no action). |
| VRAM Usage | info | menu.rs:10462 | - | likely works | Read-only status line (no action). |
| System RAM | info | menu.rs:10463 | - | likely works | Read-only status line (no action). |
| Textures | info | menu.rs:10465 | - | likely works | Read-only status line (no action). |

### Testing > Engine Tools > Memory Scanner
`SubmenuId::MemoryScanner`, built at `src/menu.rs:10469`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Value Type | slider | menu.rs:10478 → menu.rs:13438 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Target Value | slider | menu.rs:10479 → menu.rs:13444 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| First Scan (Writable Title RAM) | action | menu.rs:10480 → menu.rs:13452 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Next Scan: Equal to Target | action | menu.rs:10481 → menu.rs:13458 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Next Scan: Changed | action | menu.rs:10482 → menu.rs:13458 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Next Scan: Unchanged | action | menu.rs:10483 → menu.rs:13458 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Next Scan: Increased | action | menu.rs:10484 → menu.rs:13458 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Next Scan: Decreased | action | menu.rs:10485 → menu.rs:13458 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Clear Scan Results | action | menu.rs:10486 → menu.rs:13470 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| *Hits (…) / Select=Write* | section | menu.rs:10488 | | | |
| …  =  … | action | menu.rs:10497 → menu.rs:13463 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |

### Testing > Engine Tools > RVA Bridge Inspector
`SubmenuId::RvaInspector`, built at `src/menu.rs:10507`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| RVA Config | info | menu.rs:10513 | - | likely works | Read-only status line (no action). |
| Main-Thread Cheat Hook | toggle | menu.rs:10514 → menu.rs:13417 | 53: `cam_fov_deg`, `cam_mat_base`, `cam_update_callsite` +49; all set | likely works | Wired: calls `hook::install`. Not confirmed in game. |
| Main-Thread Ticks | info | menu.rs:10515 | - | likely works | Read-only status line (no action). |
| Hot-Reload rvas.json (Ctrl+F7) | action | menu.rs:10516 → menu.rs:13416 | none (menu value only) | duplicate | Same action as Testing > Engine Tools > "Hot-Reload Config & RVAs (Ctrl+F7)" (menu.rs:10448). |
| Detach Last Spawned Car | action | menu.rs:10517 → menu.rs:13431 | 1: `cheat_vehicle_handle`; all set | likely works | Wired: calls `trainer::detach_last_spawned_vehicle`. Not confirmed in game. |
| *Resolved Pointers* | section | menu.rs:10518 | | | |
| LocalPlayerPed* | info | menu.rs:10519 | - | likely works | Read-only status line (no action). |
| In Vehicle | info | menu.rs:10520 | - | likely works | Read-only status line (no action). |
| Ped Pool | info | menu.rs:10521 | - | likely works | Read-only status line (no action). |
| Vehicle Pool | info | menu.rs:10522 | - | likely works | Read-only status line (no action). |
| Object Pool | info | menu.rs:10523 | - | likely works | Read-only status line (no action). |
| Active Waypoint | info | menu.rs:10525 | - | likely works | Read-only status line (no action). |
| Built-In Vehicle Hashes | info | menu.rs:10526 | - | likely works | Read-only status line (no action). |
| Catalogs (V/P/W) | info | menu.rs:10527 | - | likely works | Read-only status line (no action). |
| Active Loop Mask | info | menu.rs:10528 | - | likely works | Read-only status line (no action). |

### Testing > Water & Sea Level
`SubmenuId::WaterSeaLevel`, built at `src/menu.rs:9211`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| *Global Sea Level* | section | menu.rs:9222 | | | |
| Sea Level Offset (m) | slider | menu.rs:9223 → menu.rs:14322 → hook.rs:8841 `SetSeaLevelOffset` | 2: `water_height_offset`, `water_manager`; all set | likely works | Wired: sends `SetSeaLevelOffset`. Not confirmed in game. |
| Ocean Wave / Sea State | slider | menu.rs:9230 → menu.rs:14342 → hook.rs:8844 `SetWaterSeaState` | 1: `set_water_sea_state`; all set | likely works | Wired: sends `SetWaterSeaState`. Not confirmed in game. |
| Reset Normal Water & Sea Level | action | menu.rs:9237 → menu.rs:14365 → hook.rs:8847 `ResetWaterAndSeaLevel` | 2: `set_water_sea_state`, `water_height_offset`; all set | likely works | Wired: sends `ResetWaterAndSeaLevel`. Not confirmed in game. |
| *Flood & Drain Presets* | section | menu.rs:9243 | | | |
| Normal Sea Level (0 m) | action | menu.rs:9244 → menu.rs:14327 → hook.rs:8847 `ResetWaterAndSeaLevel` | 3: `set_water_sea_state`, `water_height_offset`, `water_manager`; all set | likely works | Wired: sends `ResetWaterAndSeaLevel`, `SetSeaLevelOffset`. Not confirmed in game. |
| Ankle Flood (+3 m) | action | menu.rs:9245 → menu.rs:14327 → hook.rs:8847 `ResetWaterAndSeaLevel` | 3: `set_water_sea_state`, `water_height_offset`, `water_manager`; all set | likely works | Wired: sends `ResetWaterAndSeaLevel`, `SetSeaLevelOffset`. Not confirmed in game. |
| Street Flood (+8 m) | action | menu.rs:9246 → menu.rs:14327 → hook.rs:8847 `ResetWaterAndSeaLevel` | 3: `set_water_sea_state`, `water_height_offset`, `water_manager`; all set | likely works | Wired: sends `ResetWaterAndSeaLevel`, `SetSeaLevelOffset`. Not confirmed in game. |
| Rooftop Flood (+25 m) | action | menu.rs:9247 → menu.rs:14327 → hook.rs:8847 `ResetWaterAndSeaLevel` | 3: `set_water_sea_state`, `water_height_offset`, `water_manager`; all set | likely works | Wired: sends `ResetWaterAndSeaLevel`, `SetSeaLevelOffset`. Not confirmed in game. |
| Atlantis Deep Flood (+60 m) | action | menu.rs:9248 → menu.rs:14327 → hook.rs:8847 `ResetWaterAndSeaLevel` | 3: `set_water_sea_state`, `water_height_offset`, `water_manager`; all set | likely works | Wired: sends `ResetWaterAndSeaLevel`, `SetSeaLevelOffset`. Not confirmed in game. |
| Drain Ocean (-50 m) | action | menu.rs:9249 → menu.rs:14327 → hook.rs:8847 `ResetWaterAndSeaLevel` | 3: `set_water_sea_state`, `water_height_offset`, `water_manager`; all set | likely works | Wired: sends `ResetWaterAndSeaLevel`, `SetSeaLevelOffset`. Not confirmed in game. |
| *Water Telemetry* | section | menu.rs:9250 | | | |
| Snapshotted Water Quads | info | menu.rs:9251 | - | likely works | Read-only status line (no action). |

### Testing > Presets
`SubmenuId::StudioPresets`, built at `src/menu.rs:10377`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Golden Hour Mode | toggle | menu.rs:10378 → menu.rs:13298 | none (menu value only) | likely broken | Partly dead: sets clock/filter but its slow-motion part writes `timescale`, which nothing reads (see Game Speed). |
| 1986 Mode | action | menu.rs:10379 → menu.rs:13328 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Panic Button | action | menu.rs:10380 → menu.rs:13365 → hook.rs:8122 `ReplenishAndRepair` | 11: `get_ped_net_player`, `get_wanted_comp_ex`, `cheat_replenish_and_repair` +8; all set | likely works | Replenish + clear wanted work through the hook; the "reset game speed" part writes `timescale`, which nothing reads. |
| Thermal Vision | toggle | menu.rs:10381 → menu.rs:13381 | none (menu value only) | duplicate | Same as Screen Filters > "FLIR Thermal Vision" (`menu.rs:13381` just sets `vision_preset = 2`). |

## Settings
`SubmenuId::Settings`, built at `src/menu.rs:10709`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Themes | menu | menu.rs:10711 | - | likely works | Opens submenu `SettingsThemes` (listed below). |
| UI Style | slider | menu.rs:10712 → menu.rs:17786 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Menu Colours | menu | menu.rs:10713 | - | likely works | Opens submenu `SettingsColours` (listed below). |
| Menu Fonts | menu | menu.rs:10714 | - | likely works | Opens submenu `SettingsFonts` (listed below). |
| Menu Position | menu | menu.rs:10715 | - | likely works | Opens submenu `SettingsMenuPos` (listed below). |
| FreeCam Keys | menu | menu.rs:10717 | - | duplicate | Second way into a submenu already reachable from Player > "FreeCam Keys" (menu.rs:5828). |
| Open Keybind | slider | menu.rs:10719 → menu.rs:17880 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Controller Prompts | slider | menu.rs:10720 → menu.rs:12988 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Menu Language | slider | menu.rs:10721 → menu.rs:17240 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Reload Language Packs | action | menu.rs:10728 → menu.rs:17266 | none (menu value only) | likely works | Wired: calls the overlay module. Not confirmed in game. |
| *Startup Preset (Auto-Restore on Boot)* | section | menu.rs:10734 | | | |
| Save Current Preset for Next Start | action | menu.rs:10740 → menu.rs:12995 | none (menu value only) | duplicate | Same action as Testing > "Save Preset for Next Start" (menu.rs:10372). |
| Load Saved Preset Now (…) | action | menu.rs:10741 → menu.rs:13017 | none (menu value only) | duplicate | Same action as Testing > "Load Preset Now" (menu.rs:10373). |
| Auto-Apply Preset on Game Start | toggle | menu.rs:10742 → menu.rs:13030 | none (menu value only) | duplicate | Same action as Testing > "Apply Preset on Start" (menu.rs:10374). |
| Clear Saved Preset | action | menu.rs:10743 → menu.rs:13049 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| *Visuals & Behaviour* | section | menu.rs:10744 | | | |
| Gradients | toggle | menu.rs:10745 → menu.rs:17800 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Titlebox Globe | toggle | menu.rs:10746 → menu.rs:17801 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Thin Line Over Footer | toggle | menu.rs:10747 → menu.rs:17802 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Centre Title | toggle | menu.rs:10748 → menu.rs:17803 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Centre Options | toggle | menu.rs:10749 → menu.rs:17804 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Centre Breaks | toggle | menu.rs:10750 → menu.rs:17805 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Mouse Support | toggle | menu.rs:10751 → menu.rs:17806 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Shop Header Banners | toggle | menu.rs:10752 → menu.rs:17807 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Show Item Preview PNGs | toggle | menu.rs:10753 → menu.rs:17808 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Show Description Bar | toggle | menu.rs:10754 → menu.rs:13295 | none (menu value only) | duplicate | Same action as Testing > HUD Options > "Show Description Bar" (menu.rs:10440). |
| Quick Hotkeys (Alt+H/B/V/T) | toggle | menu.rs:10755 → menu.rs:17879 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Sync Tide's Trainer With Config File | toggle | menu.rs:10756 → menu.rs:18136 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Proxy Diagnostic Log | toggle | menu.rs:10757 → menu.rs:18140 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Save Config Now | action | menu.rs:10758 → menu.rs:18145 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Reset Menu Settings | action | menu.rs:10759 → menu.rs:18155 | none (menu value only) | likely works | Wired: stores a menu value (`cfg`) used by the next action. Not confirmed in game. |

### Settings > Themes
`SubmenuId::SettingsThemes`, built at `src/menu.rs:10762`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| UI Style | slider | menu.rs:10764 → menu.rs:17786 | none (menu value only) | duplicate | Same action as Settings > "UI Style" (menu.rs:10712). |
| Save Current Theme As... (.ini) | action | menu.rs:10765 → menu.rs:11037 | none (menu value only) | likely works | Wired: opens a text prompt. Not confirmed in game. |
| *Saved Custom Themes* | section | menu.rs:10767 | | | |
| (generated) name | action | menu.rs:10769 → menu.rs:17735 | none (menu value only) | likely works | Wired: calls `trainer::load_custom_theme`. Not confirmed in game. |
| *16 Built-In Themes* | section | menu.rs:10777 | | | |
| (generated) theme.name | pick | menu.rs:10779 → menu.rs:17729 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |

### Settings > Menu Colours
`SubmenuId::SettingsColours`, built at `src/menu.rs:10789`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| (generated) target.title() | menu | menu.rs:10802 | - | likely works | Opens submenu `SettingsColourEdit` (listed below). |
| Rainbow Mode | toggle | menu.rs:10809 → menu.rs:17767 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |

### Settings > Menu Colours > (colour being edited)
`SubmenuId::SettingsColourEdit`, built at `src/menu.rs:10812`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Red | slider | menu.rs:10814 → menu.rs:17743 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Green | slider | menu.rs:10815 → menu.rs:17747 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Blue | slider | menu.rs:10816 → menu.rs:17751 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| Opacity | slider | menu.rs:10817 → menu.rs:17755 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |
| *Presets* | section | menu.rs:10818 | | | |
| (generated) name | pick | menu.rs:10821 → menu.rs:17759 | none (menu value only) | likely works | Wired: menu-side only. Not confirmed in game. |

### Settings > Menu Fonts
`SubmenuId::SettingsFonts`, built at `src/menu.rs:10831`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Title | menu | menu.rs:10832 | - | likely works | Opens submenu `SettingsFontEdit` (listed below). |
| Options | menu | menu.rs:10833 | - | likely works | Opens submenu `SettingsFontEdit` (listed below). |
| Selected Option | menu | menu.rs:10834 | - | likely works | Opens submenu `SettingsFontEdit` (listed below). |
| Option Breaks | menu | menu.rs:10835 | - | likely works | Opens submenu `SettingsFontEdit` (listed below). |

### Settings > Menu Fonts > (font being edited)
`SubmenuId::SettingsFontEdit`, built at `src/menu.rs:10838`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| (generated) f.name() | pick | menu.rs:10841 → menu.rs:17770 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |

### Settings > Menu Position
`SubmenuId::SettingsMenuPos`, built at `src/menu.rs:10851`.

| Item | Type | Code | rvas keys | Verdict | Why |
|---|---|---|---|---|---|
| Offset X | slider | menu.rs:10852 → menu.rs:17776 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Offset Y | slider | menu.rs:10853 → menu.rs:17779 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |
| Reset Default Position | action | menu.rs:10854 → menu.rs:17782 | none (menu value only) | likely works | Wired: changes a TidesTrainer.ini setting used by the overlay. Not confirmed in game. |

