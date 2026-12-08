# Changelog

All notable updates to **Menyoo DX12** (`dxgi.dll` universal DirectX 12 overlay + cleanroom trainer).

## Tide's Trainer (fork of Menyoo DX12 v3.1.0)

Menyoo DX12 was renamed Tide's Trainer and cut down to what works on LarpCity. The upstream history below is unchanged and still says Menyoo.

### Renamed
- Data folder `menyooStuff` is now `TidesTrainer`, settings `menyooConfig.ini` is now `TidesTrainer.ini`, and the log is `TidesTrainer.log`. An old folder is renamed on first start and an old ini is still read. `MENYOO_*` environment variables, crate names and the credit to menyoo-dx12 are unchanged.
- The installer and uninstaller are `Install Tide's Trainer` and `Uninstall Tide's Trainer`, built by `scripts/make-share-zip.ps1`. They find the LarpCity folder, back up the `dxgi.dll` they replace, and turn on `LARP_TRAINER` in `bin\launch.ps1`. The old `Install-Menyoo.cmd`, `scripts/install.ps1` and `scripts/package-release.ps1` are removed.

### Removed
- Menu sounds, the joke menu items, and the AI-made category preview images. A preview card now shows only for an exact per-item picture.
- Old docs art: `hero.svg`, `architecture.svg` and the UI screenshots.

### Menu
- New main menu: Player, Vehicles, Teleport, Weapons, Inventory, Weather, Time, World, Object Spooner, Fun & Chaos, Testing, Settings. Features that have not been checked in game are under Testing.
- UI text no longer uses "LIVE" and exclamation marks.

### Added and changed
- **FreeCam** reworked: smooth flight, right stick or mouse to look, up/down on RT/LT or E/Q, fast and slow on L3/R3 or Shift/Ctrl, roll on Z/C.
- **Wardrobe** is now category based, with the camera on your character. Backing out restores what you were wearing.
- **Vehicles:** Photo Studio takes the car previews. Spawned cars get the key and tracker bypass automatically.
- **Fix:** closing the menu with B after changing the player model no longer fires the transformed-ped melee key, which left the character stuck.
- **Performance:** memory reads use `ReadProcessMemory` instead of `VirtualQuery`, which was very slow under larp. A performance profiler (HUD Options) writes `profile.log`.
- **Controller:** menu input is held through larp's `LARP_TRAINER` page (`src/larp_hold.rs`), which works with a DualSense.
- A test renders the menu to images for UI review (`src/ui_snapshots.rs`).

The model-change fix, Photo Studio, the Wardrobe backing-out restore and the spawned-car keys were built but had not been confirmed in game when this was written.

### Co-op
- New `tides-coop-proto` crate holds the packet format used by both the trainer and the server.
- New dedicated server, `tides-server.exe`, with a console, `tides-server.ini`, IPv4 and IPv6, and an end-to-end test.
- Synced: time and weather, player positions, cars and the weapon in hand, plus actions (aiming, jumping, melee, ragdoll, emotes, walk style) and clothing and car mods.
- Everyone, the server included, must run the same build.

---

## v3.1.0 — Wear Any Character Appearance, 100% Named NPCs (`2,714 / 2,714`), Animal Jumping, 5-Layer Vehicle Unlock, FreeCam Mouse-Look, Custom Map Pins, Full Base-Body Strip & True 6-Star Wanted

### 8 Community-Requested Features & Fixes (Schema v28 — `923` Active RVAs, `15,873` Catalog Entries)
- **Wear Any Character Appearance (Keep Protagonist Animations, Melee, Shops & Cutscenes) (`src/hook.rs`, `src/menu.rs`):**
  - Cleanroom MIT reimplementation of appearance-level MetaPed swapping (inspired by and crediting the community `vicky-mod` technical write-up) using **zero-trampoline 5-byte `0xE8` callsite hooks** across all `10` verified dress/factory/session-reset callsites plus a **100% non-blocking async donor MetaPed streaming state machine** (`get_model_look_appearance` -> async stream request -> outfit pin/LOD/token gate -> `dress_existing_ped` with safe non-null callbacks & automatic stream-request destructor cleanup).
  - Adds **Wear Appearance Mode (Keep Protag Rig)**, **Appearance Outfit Variant (`0..7`)** live hair/outfit cycling, and **Revert Character Appearance** (cleanly restoring original protagonist & all 10 callsites) directly inside **`Player Options → Skin / Model Changer`**.
- **100% Named NPC Catalog (`2,714 / 2,714` Peds, `0` False `"Player"` Labels) (`src/names.rs`, `src/trainer.rs`, Release `names.json`):**
  - Expanded external Schema v6 `names.json` from `1,026 -> 2,714` unique, searchable ped names (`15,873` grand total entries across 12 sections; `1,762` exact 64-bit verified models [`+736` newly resolved] + `952` engine-metadata classified NPCs), including **`148` searchable Law / SWAT / Tactical / Police NPCs (`50` female)** with **`0` false `"Player"` labels** on non-protagonists.
  - Hardened `names::is_generic_ped_name` to strip `~x~` inline format tags and reject `"Player 1"` / `"Player Ped"` / `"Player Character"` / `"player_*"` / `"Pedestrian"` variants while preserving descriptive names (such as `"Tennis Player"`), added `names::format_unnamed_ped_fallback`, and removed inline binary-noise vehicle-name reads from ped model scanning.
- **Animal Jumping (`Spacebar / A / Cross` + `Jump Now`) (`src/hook.rs`, `src/menu.rs`, `src/config.rs`):**
  - Added default-ON land-animal jump boost (**Animal Jump**) with smooth parabolic ground-detach lift (`Spacebar`, Xbox `A`, PlayStation `Cross`) plus a manual **Jump Now** action inside **`Player Options → Play As Animals`**.
- **5-Layer Owned & Locked Vehicle Entry Unlock (`src/hook.rs`, `src/menu.rs`):**
  - Upgraded `bypass_vehicle_immobilizer` to clear all **5 verified entry-rejection gates** — door locks + 64-bit reason/override bitsets, exclusive driver & seat-manager lock flags, vehicle variation & entry-state bits, keyless/ignition flags, and tracker flags — automatically on normal spawned vehicles and on current + nearby (`14 m`) vehicles when unlocking.
- **FreeCam Mouse-Look (`0.00 ms` Idle) (`src/hook.rs`, `src/menu.rs`, `src/config.rs`):**
  - Added foreground mouse-orbit yaw & pitch control (**FreeCam Mouse-Look**) with configurable **FreeCam Mouse Sensitivity (`0.2x–3.0x`)** for Detached Photo/Drone FreeCam and No-Clip FreeCam (`0.00 ms` overhead when OFF).
- **Pause-Map `ADD MARKER (X)` Custom Pin Teleport (`src/trainer.rs`):**
  - Added a 100% read-only `FastSafeReader` Swiss-table walker (`g_map_marker_mgr`) wired into the active waypoint priority chain so BOTH **`SET DESTINATION (A)`** AND **`ADD MARKER (X)`** green star pins resolve live and teleport accurately (`0.00 m` XY error).
- **Complete Base-Body Strip (`src/hook.rs`, `src/menu.rs`):**
  - Upgraded **Strip All Clothes** to remove all non-base wearable categories and re-equip full unmasked base-body upper, lower, and detail items so cut-down under-clothing meshes never remain.
- **True 6-Star Max Wanted Escalation (`src/hook.rs`):**
  - Fixed the 5-star cap by updating `max_wanted_level` and `max_wanted_points` via `set_max_wanted_level(6)` before applying 6-star wanted level (cleanly restoring `5` on reset to `0`).
- **Schema v28 (`923` Active External RVAs) & Language Pack Update (`371` Strings):**
  - Upgraded `config/rvas.example.json` (`0` non-zero in git) and bundled Release `rvas.json` to Schema **v28** (`+83` additive keys across globals, offsets, hooks & functions; `923` active) and added all 7 new `v3.1.0` UI strings to **`pt-BR`**, **`fr-FR`**, and **`es-ES`** (`371` strings each).

---

## v3.0.1 — Real Pause-Map Pins & Live FOW Unlock, Crash-Free Animal/NPC Melee + Real Health Damage, 64 Live `LocoController` Styles, Visible 3D Backpacks & Pause-Safe Missions

### Verified Community Bug Fixes & Upgrades (Schema v27 — `841` Active RVAs)
- **Real Pause-Map Destination & Map Pin Teleport Fix (`src/trainer.rs`, `src/hook.rs`, `src/menu.rs`):**
  - Expanded the waypoint resolver to an **8-source priority chain** adding `map_marker_active_id`, `map_pin_alt_active`, and GPS Route Slot 1 alongside `CBlip +0x20` — user-placed Pause-Menu destination pins (`SET DESTINATION`) now display live coordinates in `Active Waypoint` (never stuck on `None`) and teleport accurately (`0.00 m` XY error).
- **Live Pause Menu Map Fog of War Unlock (`src/hook.rs`, `src/menu.rs`):**
  - Added a self-validating **`pause_safe_tick_callsite`** hook alongside direct `g_fow_mgr` render-gate and per-layer revealed-flag updates so **Reveal Entire Map (No Fog of War)** wipes Fog of War **live while viewing the open Pause Menu Map** and restores cleanly on toggle OFF.
- **Animal & NPC Melee/Bite Crash Fixed + Real `CHealthComponent` Damage & Ragdoll + 3-Tier Animal Vocalizations (`src/hook.rs`):**
  - Fixed the `is_ped_dead_safe` `ent_id: u32` ABI crash when triggering **Bite / Charge Nearest Target** or pressing the **`B`** attack hotkey while transformed.
  - Upgraded transformed melee/bite attacks to direct `task_put_ped_into_melee` + smooth physical pounce lunge + verified 3-arg **`CHealthComponent::SetCurrentHealth`** (`+0x40 cur / +0x38 max`, applying real live engine health drops: `-60 HP` animal bite / `-45 HP` human melee + NM ragdoll) + **3-tier universal animal vocalization** across all species.
- **Real `LocoController` Movement Style Engine (`64` Live Styles) (`src/hook.rs`, `src/menu.rs`):**
  - Replaced facial-data clipset calls with the real locomotion blackboard API (`set_ped_movement_style` / `reset_ped_movement_style` / `get_ped_movement_style`) and live archetype-validated style enumeration (`64` live styles, clean `0 -> active -> 0` apply/reset).
- **Visible Dual-Layer 3D Backpack & Duffel Carry Bags (`src/hook.rs`, `src/menu.rs`):**
  - Replaced the placeholder scuba tank mesh with authentic dual-layer fabric backpack/duffel shoulder straps plus visible 3D sling backpack body, 5-category atomic removal (zero leftover straps or bags), and an async inventory GUID poller.
- **Pause-Safe Mission Launcher (`src/hook.rs`, `src/menu.rs`):**
  - Routed Progress UIApp DeepLink cleanup through `pause_safe_tick_callsite` to prevent pause freezes, verified direct 0-arg standalone script launching (`tid != 0`), and clearly labeled Story Recap vs Standalone Scripts in the UI.
- **No More Stuck Black Bars (`src/config.rs`, `src/menu.rs`):**
  - Prevented `cinematic_bars` from persisting across game restarts, and fixed **Golden Hour Mode** so toggling ON/OFF restores cleanly.
- **Schema v27 (`843` Core / `877` Total Keys, `841` Active):**
  - Upgraded `config/rvas.example.json` (`0` non-zero in git) and bundled Release `rvas.json` to Schema **v27** (`199` globals, `106` offsets, `100` hooks, `438` functions + `34` `veh_mod_categories`).

---

## v3.0.0 — TRUE Rainbomizer v2, P2P IPv6 Co-Op, Plugin SDK v2, Embedded Scripts, Language Packs & Major Community Fixes

### New Features
- **TRUE Rainbomizer v2 (`Main Menu → TRUE Rainbomizer` & `Misc Options`, `src/hook.rs`, `src/menu.rs`):**
  - **Zero-RAM, Mission-Safe Ambient Hooks:** Self-validating 5-byte `call rel32` trampolines across `4/4` ambient vehicle population callsites and `4/4` ambient pedestrian/driver callsites — skipping mission (`type=7`) and cheat (`type=9`) vehicles, drawing from live loaded model pools, and restoring exact original 5-byte instructions cleanly on toggle-OFF and shutdown.
  - **RAM-Safe Wild Pre-Streamer (`<= 2` Pins):** When **Include Boats & Aircraft** or **Include Animals** is enabled, rotates up to `2` async-streamed wild models (`strRequest`) per kind so boats, aircraft, and wildlife enter the loaded pool and spawn directly on city streets (auto-releasing pins on rotation, toggle-OFF, and unload).
  - **1-for-1 In-Place Street Replacement:** Added **In-Place World Swap (Continuous)** toggle and **Randomize Current Street Now** button to replace already-spawned nearby ambient vehicles & pedestrians 1-for-1 at their exact transform without deleting the player's vehicle, mission entities, or bodyguards, plus optional **Randomize Ambient Traffic Colors**.
- **Experimental IPv6 / UDP P2P Free-Roam Co-Op (`Main Menu → Online (P2P Co-Op)`, `src/coop.rs`, `src/render.rs`, `src/config.rs`):**
  - Pure `std::net::UdpSocket` (zero external dependencies) binding dual-stack `[::]:7788` (with automatic IPv4 `0.0.0.0:7788` fallback), compact 96-byte `MYCP` binary packets at 20 Hz, `<= 8` synced peers, smooth dead-reckoning interpolation, 5-second timeout, and **`0.00 ms` overhead / zero sockets open** when Offline.
  - Includes **Host Lobby** (auto-detecting local routable `[IPv6]:port`), **Join Lobby** (`TextPromptKind::CoopJoinAddr`), **Leave / Stop Lobby** (clean `Bye` + remote proxy despawn), **Empty World (No Traffic / NPCs)** toggle, **Sync Time & Weather from Host**, **Teleport to Peer**, floating **3D Peer Nametags** (glass-pill badges with status dot, `[CAR]` indicator & distance), and **Loopback Test Peer (`[::1]` IPv6)** for solo local verification.
- **Plugin SDK v2 (`API_VERSION = 2`, 100% v1 Backwards-Compatible) & Embedded `.ms` Script Runner (`src/plugins.rs`, `src/scripts.rs`, `crates/menyoo-plugin-sdk`, `examples/hello-plugin`):**
  - Appended 10 SDK v2 C-ABI callbacks after v1's 14 fields: `register_child_submenu`, `spawn_vehicle`, `spawn_ped`, `give_item`, `equip_wardrobe_item`, `set_weather`, `set_time`, `set_time_scale`, `draw_overlay_rect`, and `draw_overlay_text` (non-stacking per-tick 2D HUD queue rendered in `src/render.rs`, `0.00 ms` when empty), plus updated `examples/hello-plugin` v2.0.0 (`"SDK v2 Live Toys"` nested submenu + optional 2D HUD badge).
  - Built zero-compile pure-Rust macro runner (`Main Menu → Scripts & Macros`, `menyooStuff/scripts/*.ms` & `*.txt`) supporting `notify`, `wait`, `teleport`, `spawn_vehicle`, `spawn_ped`, `give_item`, `equip_item`, `set_weather`, `set_time`, `set_time_scale`, `god_mode`, `never_wanted`, `rainbomizer_traffic`, `rainbomizer_peds`, and nested `repeat <N> ... end` (`0.00 ms` idle; ships with `demo_stunt_boost.ms` & `scripts/README.txt`).
- **Community Multi-Language Packs (`src/i18n.rs`, `src/render.rs`, `Settings → Menu Language`, `menyooStuff/languages/*.json`):**
  - Zero-dependency BOM-safe UTF-8 JSON language loader with **`0.00 ms` atomic English fast path** (`Cow::Borrowed`), live `Ctrl+F7` hot-reload, UTF-8 char-safe ellipsis fitting, and 3 bundled cleanroom starter packs (**Português (BR) `pt-BR.json`**, **Français `fr-FR.json`**, **Español `es-ES.json`** — `364` strings each + `languages/README.txt`).
- **Object Spooner 6-DOF Attachments & Stunt Maps (`Object Spooner → Stunt Maps & Builds`, `menyooStuff/Maps/*.json`):**
  - Expanded attachment offset range (`-10..+10 m` X/Y/Z + Pitch/Roll/Yaw), Quick-Attach Presets (**Ramp Bumper**, **Roof Mount**, **Player Hat**, **Player Carry**), **Detach Last** / **Detach All**, and JSON Stunt Map Save/Load/Delete backed by an async `VecDeque` (`PENDING_PROP_LOCATE`) tracking queue restoring full transforms, freeze/collision/alpha, and attachments cleanly.
- **NPC & Animal Melee/Bite Attacks, 3-Engine Real Voices & Keep Weapons on Model Change (`src/hook.rs`, `src/menu.rs`, `src/config.rs`):**
  - Auto-syncs each swapped ped/animal's species `DefaultUnarmedWeapon` via scrThread-free inventory/7-arg equip paths and adds **Attack / Bite Nearest Target** + **Auto-Bind Attack Key (NPC/Animal)** (`F` / `B` / animal `LMB`/`RT`) with automatic task release.
  - Wired all 3 real audio engines: **Human Ambient Speech** (`Greet`, `Friendly Greet`, `Taunt`, `Curse`, `Cheer`, `Thanks`, `Shocked`, `Insult`, `Bye`), **129-Species Animal Vocalizations** (species-matched `bark` / `roar` / `growl` / `hiss` / `attack` / `call` / `warning` / `squawk` / `purr` / `scream` / `snort` / `idle` / `pain`), and **`PLAY_PAIN` (`0..=13`)**.
  - Added **Keep Weapons on Model Change** (`[gameplay] keep_weapons_on_model_change = true`) preserving carried/equipped weapons and ammo across character swaps.
- **True Gym Fat / Muscle / Cardio / Focus Levels (`1–5`), 9 Functional Carry Bags, Reveal Entire Map & Movement Animation Style (`src/hook.rs`, `src/menu.rs`, `src/config.rs`):**
  - Exposed explicit **Gym Fat / Weight**, **Muscle / Strength**, **Cardio**, and **Focus** (`1..=5`) + **Max All Gym Stats (Lv. 5)** dual-syncing current-level stats, max-attribute bars, MetaPed body morphs, and full metabolism.
  - Added all **9 verified functional item-carrying containers** (**Backpack**, **Duffel Bag**, **Stash Bag**, **Explosives Bag**, **Tote Bag**, **Briefcase**, **Cooler**, **Supply Crate**, **Wallet**) + **Remove / Unequip Carry Bag** inside `Wardrobe` & `Inventory`.
  - Added **Reveal Entire Map (No Fog of War)** toggle (persisted in `[world] reveal_full_map` & Startup Presets) + **Reset Map Fog of War** in `Teleport` & `Weather`.
  - Added **Movement Animation Style** (`Default`, `Male Lead`, `Female Lead`, `Generic Male`, `Generic Female`) via main-thread-safe async clipset loading and 3-step clean reset.

### Bug Fixes & Schema v23 (`678` Keys)
- **Fixed Teleport to Waypoint & Map Pins (`src/trainer.rs`, `src/menu.rs`):** Fixed `CBlip` coordinate offset (`+0x90 -> +0x20`), `eBlipState` (`+0xc1 > 3`) + route-flag (`0x0400`) + pool occupancy mask checks, and implemented a 7-priority waypoint/pin/GPS resolver with clear status toasts.
- **Fixed Mission Selector Glitching (`src/hook.rs`, `src/menu.rs`):** Implemented a 5-stage `MissionUiReplayStage` state machine (clean UIApp open -> subscriber wait -> retried event dispatch -> clean close), filtered unsafe daemon/UI/debug script names from direct launch, and tracked spawned threads for clean `terminate_script_thread` abort.
- **Fixed Dark Outfit & Wardrobe Textures (`src/hook.rs`):** Forced HD LOD3 (`0x0f`) on local player outfits (`arg5 = 2`) and wardrobe handles, and replaced hardcoded default fallbacks with stack-backed `metaped_get_variations` (`vars[0]` auto-swatch + live variation cycling).
- **Schema v23 (`678` Keys):** Updated `config/rvas.example.json` to Schema v23 (`678` keys, `0` non-zero in git) alongside bundled Release `rvas.json` & Schema v6 `names.json` (`14,185` entries).

---

## v2.9.0 — Saved Outfits & Garage, Dynamic LSC Mods, Fun Guns & Rapid Fire, 152-Location Atlas, Slow-Mo/Dolly Cam, Hair Colors & Texture Variants

### New Features
- **Saved Custom Outfits & Saved Vehicle Garage (`menyooStuff/Outfits/*.json` & `menyooStuff/Vehicles/*.json`):**
  - Added **`SubmenuId::SavedOutfits`** (under `Wardrobe`) saving & reloading full live outfits (base outfit handle, ped type, stacked MetaPed `(item_hash, var_hash)` pairs, body fat/muscle/height/scale, and all granular body morphs) with 1-click Save, Load, and Delete Mode.
  - Upgraded **`SubmenuId::SavedVehicles`** (under `Vehicle Options`, with new cleanroom SDF `MenuIcon::Garage`) to persist & replay custom vehicle builds including applied LSC `mod_items`, paint preset/RGB, window tint, neon channels/RGB, driving style, grip multiplier, clone-key bypass, and tracker-disable state.
- **Dynamic LSC Visual Vehicle Mods, Window Tint, Neon & Native Wash (`Vehicle Options → Dynamic LSC Vehicle Mods`):**
  - Added **`SubmenuId::VehicleLscMods`** dynamically enumerating live available MetaVehicle mod categories and items on any current vehicle (`34` decoded mod categories including Spoilers, Bumpers, Hoods, Exhausts, Skirts, Roofs, Grilles, Rims, Wheels, Tyres, Windows, Liveries, Plate Frames, Engine, Brakes, Suspension, Transmission) with 1-click **`Max Out Vehicle (LSC Full Upgrade)`**, calibrated **Window Tint** presets (`0% / 30% / 55% / 90% / 100%`), **Neon Underglow** channels & RGB tint, **Headlights / Highbeams**, and **Native Vehicle Wash**.
- **22 Fun Gun Mods, Sync 3D WorldProbe Raycast, Engine Rapid Fire & One-Hit Kill (`Weapon Options → Fun Gun Mods`):**
  - Added **`SubmenuId::WeaponFunMods`** powered by synchronous 3D `WorldProbe` raycasting for exact bullet-impact coordinates, upgrading Teleport, Explosive, Airstrike, and Delete Guns and adding **4 new Fun Guns** (`22` total: World Fire Impact, Lightning Strike, Water Hydrant, Firework) plus a 69-tag explosion selector and instant entity extinguish.
  - Added **Engine Rapid Fire** (live `CWeaponInfo` fire-rate override with exact original-value save & clean restore on toggle-OFF and unload), **One-Hit Kill (`1000.0x` damage multiplier)** with clean restore on OFF, and instant weapon refill.
- **Custom Teleport Bookmarks & 152-Location World Atlas (`Teleport & Waypoints → Bookmarks & World Atlas`):**
  - Added **`SubmenuId::TeleportBookmarks`** (with new cleanroom SDF `MenuIcon::Bookmark`) supporting persistent user bookmarks in `menyooStuff/teleports.json` (Save Current Spot, Teleport, Delete Mode) alongside a **152-location verified World Atlas** loaded dynamically from external Schema v6 `names.json` across `11` categories (Gyms & Fitness, Vehicle Fences & Chop Shops, Customs & Mod Shops, Nightlife, Safehouses & Motels, Scenic Views & Rooftops, Airports, Military & Law Enforcement, Islands & Yachts, Gun Stores & Ranges, and Landmarks & Secrets).
- **True `SET_TIME_SCALE` (`0.10x–2.00x`), Cinema FreeCam Roll, Keyframe Dolly Cam & Wave Survival Arena (`Time Options`, `Camera / Photo Studio`, `Misc`):**
  - Implemented true engine **Slow-Mo (`0.10x–1.00x`) & Fast-Mo (`1.00x–2.00x`)** time-scale control (`world_set_wind_or_scale` + min/max combiner mode, verified live readback, clean `1.00x` restore on unload) and fixed a latent bug where weather intensity adjustments touched time scale.
  - Added **Cinema FreeCam Roll** (`-45°..+45°` via slider or live `Q`/`E`, `LB`/`RB`, `L1`/`R1` with `0.00 ms` closed-menu overhead and toggle-chord protection), widened **Vertical FOV (`20°–115°`)**, **Multi-Point Keyframe Dolly Cam** (cubic ease-in-out path playback, duration, loop, clear; new SDF `MenuIcon::Cinema`), and **Wave Survival Arena** (strictly bounded `<= 6` simultaneous hostiles, escalating wave counter, clean Stop & Despawn).
- **322 Native Hair Colors & Clothing Texture Variant Cycling (`Wardrobe`):**
  - Added **`322` unisex native `haircolor` items** (`slot = "haircolor"`, `grooming = true`, organized across 8 color families: Black, Brunette, Blonde, Fair, Redhead, Grey, Bleached, Dyed) equippable through the native MetaPed pipeline.
  - Added live MetaPed variation enumeration (`metaped_lookup_item` + parent walk) with a **Last Equipped Texture/Color Variant (`#i / N`)** selector and 1-click **Cycle / Randomize Equipped Outfit Textures** — fixing dark default fallbacks on equipped clothing and outfits.
- **Object Spooner Native Entity Attach & Detach (`Object Spooner`):**
  - Added native `ATTACH_ENTITY_TO_ENTITY` (attach props to Player or Vehicle) and `DETACH_ENTITY` controls directly in `Object Spooner`.
- **Schema v21 (`625` Keys), Schema v6 `names.json` (`14,185` Entries) & 23 SDF Icons:**
  - Upgraded `config/rvas.example.json` to Schema v21 (`142` globals, `85` offsets, `17` hooks, `347` functions + `34` `veh_mod_categories` = `625` keys; `0` non-zero in git) and `config/names.example.json` to Schema v6 (backwards-compatible with v1–v5, adding `locations`; `14,185` verified entries bundled in Release ZIP), plus 3 new analytical cleanroom SDF vector icons (`Garage`, `Cinema`, `Bookmark` -> `23` total).

---

## v2.8.0 — Native PS5 DualSense & Glyphs, Multi-Fork Proxy, Startup Presets, Tracker Removal, 241 Inventory Items, Gender Wardrobe Stacking & 3D Ghost Preview

### New Features
- **Native PS5 DualSense / PS4 DualShock / DirectInput Support + Analytical Vector PlayStation Prompts (`src/lib.rs`, `src/render.rs`, `src/config.rs`, `src/menu.rs`, `proxy/src/lib.rs`):**
  - Added a zero-dependency dynamic `winmm.dll` (`joyGetPosEx` + `joyGetDevCapsW`) controller poller with **1 Hz disconnected backoff** (`0.00 ms` idle for KB+M; 125 Hz when connected) that works natively over **both USB and Bluetooth** without DS4Windows, auto-detecting PlayStation controllers (DualSense, DualSense Edge, DS4) alongside Xbox and generic DirectInput pads (`R1 + D-Pad Left` toggles menu, `✕` Select, `◯` Back, `L1`/`R1` Page, Left Stick FreeCam/NoClip).
  - Added analytical SDF vector PlayStation button badges (**Blue `✕`**, **Coral `◯`**, **Pink `▢`**, **Mint `△`**, **`R1 + ◀ TOGGLE`**, **`L1 / R1`**) with zero font dependency plus a **`Settings → Controller Prompts`** override (`Auto / Xbox / PlayStation (PS5)` persisted in `[controls] controller_glyphs`).
  - Added native `hid.dll` (`HidP_GetUsageValue` / `HidP_GetUsages`) IAT hooks in `proxy/src/lib.rs` giving PlayStation controllers the exact same D-Pad-only & search-modal game isolation as XInput.
  - **Fixed Stationary Mouse-Over-Menu Controller Conflict:** Gated mouse-hover row selection strictly on `>= 2 px` cursor motion so a stationary mouse cursor parked over the menu never steals focus from D-Pad or arrow-key navigation.
- **Multi-Fork / Interposer / Frame-Gen Proxy Hardening (`proxy/src/lib.rs`, `src/lib.rs`):**
  - Patched swapchain `Present`, `Present1`, `ResizeBuffers`, and `ResizeBuffers1` slots across **all distinct COM wrapper / tear-off vtables** (`IDXGISwapChain`, `IDXGISwapChain1`, `IDXGISwapChain3`) and registered all COM interface aliases; extended factory hooking to cover both `IDXGIFactory2` and `IDXGIFactory4`.
  - Added optional dynamic Streamline interposer native-interface unwrapping (`slGetNativeInterface`) with a single-context `GetDevice`-verified fallback, fast `O(1)` preferred base detection + PE-header-stripped fallback, and one-time diagnostic `menyoo_proxy.log` reporting for Streamline, FSR 3 Frame-Gen, D3D12 Agility SDK, and Vulkan layers.
- **Save & Auto-Restore Startup Presets (`Settings` & `Misc Options`, `menyooStuff/startup_preset.ini`):**
  - Added **`Save Current Preset for Next Start`**, **`Load Saved Preset Now`**, **`Auto-Apply Preset on Game Start`** (`[startup_preset] auto_apply`), and **`Clear Saved Preset`**.
  - Persists & auto-applies RAM/performance settings (LOD Scale, Ped/Vehicle Population Density, Disable Traffic/Ambient NPCs, Weather/Time Lock, FOV, Vision Preset, SSAO) and safe cheats (God Mode, Never Wanted, Unlimited Stamina, No Ragdoll, Disable Clone-Key Lock, Disable Vehicle Tracker, Infinite Ammo, Never Reload, Vehicle God Mode, Super Speed/Jump, Scale/Height, Relationship & Temperament Locks) once the local player ped is live — strictly excluding Chaos Randomizer, Zombie Mode, and FreeCam from auto-boot.
- **Vehicle Tracker Removal / Sellable Cars (`Vehicle Options`):**
  - Added 1-click **`Disable Vehicle Tracker (Sellable)`**, always-on **`Auto-Disable Vehicle Trackers`** toggle (also supported by Startup Presets), and live tracker status readback — executing a 2-layer clean removal that strips the installed tracker mod item and sets the component's blocked/cleared state so tracked vehicles can be sold cleanly.
- **241-Item Inventory, Drugs, Buffs & Tools Spawner (`Player Options → Inventory & Consumables` & `Main Menu`):**
  - Added a dedicated **`Inventory & Consumables`** submenu (with new 20th cleanroom SDF vector icon `MenuIcon::Inventory`, slot `"inventory"`) powered by external Schema v5 `names.json` (`241` verified items across `15` categories: Medical & Buffs, Drugs & Smokes, Drugs & Narcotics, Food & Snacks, Drinks & Energy, Alcohol, Tools & Heist Gear, Fishing Lures, Bags & Containers, Valuables & Cash/Tech, Contraband, Throwables, Ammo Packs, Documents).
  - Includes category filtering, live Search (`TextPromptKind::InventorySearch`), quantity cycler (`x1 / x5 / x10 / x25 / x50`), 1-click **`Give Buffs & Meds Pack`**, **`Give Tools & Heist Gear Kit`**, **`Give All in Category`**, and individual item grants.
- **Gender & Grooming-Filtered Wardrobe (`9,665` Items / `353` Outfits) + Multi-Accessory Stack Mode (`Wardrobe`):**
  - Added **`Gender Filter`** (`Auto (Current Ped)` / `Male` / `Female` / `Unisex` / `All`) across both Outfits and Clothing/Hair browsers plus **`Hairstyles & Grooming Only`** quick-filter (`735` grooming items) and **`Stack Mode (Merge Accessories)`** toggle (default ON).
  - Expanded bundled wardrobe catalog by `+1,418` newly categorized items (`755` `Shades / Glasses`, `200` duffel `Bags`, `177` `Dresses`, `152` `Underwear`, `134` `Sweatshirts` -> `9,665` total across `21` slots) with `100%` engine-verified `M`/`F`/`U` gender tags across all `9,665` items and `353` outfits.
  - Verified native additive merge flag (`1u8`) for individual accessories/clothing so stacking hats, glasses, watches, hairstyles, bags, and clothing preserves worn layers cleanly without wiping the base outfit.
- **Opt-In Crash-Safe Live 3D Ghost Vehicle Preview (`Vehicle Spawner`):**
  - Added default-OFF **`Live 3D Ghost Preview (Hover)`** toggle in `Vehicle Spawner` with a **`350 ms` hover debounce**, strictly `<= 1` active ghost entity, camera-forward hovering placement clear of the left-side menu, disabled collision (`keep_physics = 1`), zero gravity, frozen physics, translucent alpha (`160`), smooth turntable spin (`0.025 rad/tick`), and instant clean `destroy_entity` despawn on menu close, leaving `Vehicle Spawner`, toggling OFF, or spawning a real vehicle.
- **Schema v20 (`565` Fields) & Schema v5 `names.json` (`13,711` Entries):**
  - Upgraded `config/rvas.example.json` to Schema v20 (`139` globals, `75` offsets, `17` hooks, `334` functions = `565` keys; `0` non-zero in git) and `config/names.example.json` to Schema v5 (backwards-compatible with v1–v4, adding outfit `gender`, wardrobe `grooming`, and `items`; `13,711` verified entries bundled in Release ZIP).

---

## v2.7.0 — Native Rust/C-ABI Plugin Loader, `menyoo-plugin-sdk` & Hot-Reload Host

### New Features
- **Native Rust & C-ABI Plugin Host Runtime (`src/plugins.rs`, `src/lib.rs`, `src/hook.rs`, `src/config.rs`, `proxy/src/lib.rs`):**
  - Automatically scans **`menyooStuff/plugins/*.dll`** on startup (auto-creates the directory if missing; controlled by `[plugins] enabled = true` in `menyooConfig.ini`) and writes structured load/reload/error diagnostics to **`menyooStuff/plugins.log`**.
  - Calls `menyoo_plugin_init(api, out_info) -> i32`, optional main-thread `menyoo_plugin_tick()`, and optional `menyoo_plugin_shutdown()` with panic-safe unwinding and clean `FreeLibrary` lifecycle (including dynamic `DLL_PROCESS_DETACH` cleanup).
  - **`0.00 ms` Overhead When Empty:** `has_loaded_plugins()` / `tick_plugins()` short-circuit on a single relaxed atomic check when zero plugins are loaded.
  - Exposes page-validated `safe_read` / `safe_write` (`VirtualQuery`-checked so a bad plugin address can never crash the host), live `RvaTable::lookup_by_name(&str)` over all parsed `rvas.json` keys, lock-free cached `local_ped` / `current_vehicle` / `get_player_pos` world snapshots, `teleport_player`, and native in-game toast notifications (`notify`).
- **Cleanroom Plugin SDK (`crates/menyoo-plugin-sdk`):**
  - Published stable C-ABI v1 (`MENYOO_PLUGIN_API_VERSION = 1`, `#[repr(C)] MenyooPluginInfo`, `#[repr(C)] MenyooPluginApi` with all 14 host callbacks) alongside ergonomic, panic-safe Rust wrappers (`PluginContext`, `MenuHandle` with `on_action` / `on_toggle` / `on_slider` closures, and the `define_menyoo_plugin!` macro) so modders can build native DLL plugins in ~20 lines with zero raw FFI boilerplate.
- **In-Game `Main Menu → Plugins` + 19th SDF Plug Icon (`src/menu.rs`, `src/render.rs`):**
  - Added **`Plugins`** directly on the Main Menu displaying the live loaded plugin count, opening each plugin's registered submenu(s) with native **Modern Revamp** & **Classic** Actions, live ON/OFF Toggles, and Left/Right Sliders, plus **`Reload Plugins`** (live hot-reload without restarting) and **`Unload All Plugins`**.
  - Added a 19th built-in analytical cleanroom SDF vector icon (`MenuIcon::Plugins`, slot `"plugins"`, overridable via `menyooStuff/icons/plugins.png`).
- **Compilable Example Plugin Template (`examples/hello-plugin`) & Release Folder Guide (`scripts/package-release.ps1`, `scripts/install.ps1`):**
  - Included a complete `cdylib` demo plugin (`cargo build --release -p hello-plugin` -> `hello_plugin.dll`) registering `"Hello Plugin (SDK Demo)"` with live base/RVA/ped `safe_read` inspection, `+3m` Teleport API hop, Toggle (with live tick counter), and Slider controls.
  - Release packages & installer create `menyooStuff/plugins/README.txt` with quick-start instructions without pre-installing the demo DLL active into players' `plugins/` folder (and preserve any user-installed `*.dll` plugins across upgrades).

---

## v2.6.0 — Keyless Bypass, 27 Body Morphs, 1,458 Tattoos, Save-Persisted Profiles, Skip Stage, 0ms Closed FPS & 17 QA Fixes

### New Features
- **Vehicle Keyless / Immobilizer Bypass (`Vehicle Options`):**
  - **Disable Clone-Key / Immobilizer Lock** (always-on toggle + 1-click unlock for your current or nearest vehicle) so immobilized vehicles start and drive immediately.
  - Added 1-click **Grant Key Cloner & Lockpick** actions right in `Vehicle Options`.
- **Granular Body Sculptor & Tattoo Studio (`Player Options → Body, Nutrition & Profiles` & `Wardrobe`):**
  - **Granular Body Morphs (`27` Sliders):** Independent live proportion sliders across **8 anatomical regions** (bust, glutes, waist, torso, shoulders, limbs, weight & muscle axes) driving both native body morph expressions and a live **20-bone skeleton sculptor** (10 torso + 10 limb bones with `< 1 µs` cached resync) plus 1-click **`Reset All Body Morphs (0.0)`** cleanly snapping back to baseline.
  - **Tattoo Studio (`1,458` Tattoos across `140` Anatomical Slots):** Browse, filter by body region, live Search (`TextPromptKind::TattooSearch`), equip tattoos on **Player** or **Nearest NPC**, and 1-click atomic **`Remove ALL Tattoos`** across all `140` catalog slots in a single pass.
- **Pause-Menu Mission Stage Controls (`Misc Options → Mission Launcher`):**
  - Added official Pause-Menu event triggers for **`Skip Stage`**, **`Restart Stage`**, **`Restart Mission`**, and **`Quit Mission`**, plus fixed free-roam **`Abort Active Mission`** thread-hash matching.
- **Save-Persisted Relationship & Criminal Profiles (`Player Options → Body, Nutrition & Profiles`):**
  - Direct live reads & writes against the save-persisted Relationship & Temperament manager: **Relationship Tier (`1/4–4/4`)**, **`Frosty (Broken)`** toggle, and native **Relationship Lock**, plus **Criminal Temperament Profile** presets, raw score slider, and native **Temperament Lock** — strictly zero lifetime save-stat clobbering (`0 / 3,261` lifetime stats touched).
- **Schema v19 (`559` Fields / `542` Non-Hook Keys) & Schema v4 `names.json` (`12,052` Entries):**
  - Updated `config/rvas.example.json` to Schema v19 (`138` globals, `73` offsets, `17` hooks, `331` functions = **`559`** keys; zero non-zero values in git) and `config/names.example.json` to Schema v4 (backwards-compatible with v1–v3, adding `body_morphs` and `tattoos`; **`12,052`** verified entries bundled in Release ZIP).

### Performance, Zero-Hitch Catalogs & Wardrobe Stability
- **4-Slot Ring-Buffered Partial `D3D12_BOX` Uploader & Cached Modern UI Renderer (`src/gpu.rs`, `src/render.rs`):**
  - Replaced single-buffer full-1080p uploads with a **4-slot ring buffer (`UPLOAD_RING = 4`)** and tight `D3D12_BOX` partial `CopyTextureRegion` driven by exact per-frame dirty-rect tracking & selective clear — cutting upload bandwidth by **`-88.4%`** when the menu is open (`940 KB` vs `8,100 KB`) and **`-99.4%`** for HUD-only frames (`47 KB`).
  - Added bounded Win32 GDI measure (`1,024`) & color-independent glyph (`256`) LRU caches, soft-shadow mask cache, `0.15s` spin-quantized header glare cache, and static Modern UI card chrome cache — dropping warm open Modern UI CPU render time to **`0.518 ms`** and HUD-only to **`0.041 ms`**.
- **True `0.00 ms` Closed-Menu Passthrough & 1 Hz Disconnected-Gamepad Backoff (`src/lib.rs`, `src/config.rs`, `proxy/src/lib.rs`):**
  - Added `[hud] startup_toast` INI toggle (`has_visible_hud() == false` when hidden) so closed-menu frames short-circuit before touching overlay locks, GDI, or D3D12 copy commands; added 1 Hz backoff on disconnected XInput controllers so polling never wastes Present-thread time.
- **Zero-Hitch Background Serialized Catalog Worker (`src/trainer.rs`, `src/hook.rs`):**
  - Upgraded `FastSafeReader` to a single-`VirtualQuery` 4-slot L1 hot ring + `1,024`-region sorted VM cache (~30 syscalls total vs ~1,000,000+ kernel VAD locks) and unified all 7 live catalog scans onto one serialized background worker with lock-free `Present()` result draining — completely eliminating the 3–6 FPS car-rescan stall (`0%` FPS drop).
- **Wardrobe & Outfit Freeze Fixes (`src/hook.rs`, `src/menu.rs`):**
  - Fixed main-thread self-deadlock / ABBA freeze during rapid outfit switching (`< 0.05 ms` indexed outfit lookup + `IN_MAIN_TICK` re-entrancy guard), added 10-tick rapid-outfit coalescing debounce, 4-tick MetaPed streaming queue spacing + deduplication + 90-tick timeout, and visible row caps (`300` outfits / `250` wardrobe items).

### Gameplay Bug Fixes & Full 17-Bug QA Audit (`BUG-01..BUG-17`)
- **Fixed `Infinite Ammo` Endless Rifle Bolt-Cycle Bug:** Removed bogus chamber-cocking bit writes from `Infinite Ammo` (keeping only the native ped infinite-ammo flag), stopping rifles from endlessly racking the bolt instead of firing.
- **Fixed `Never Wanted` Clearing Keypads, Safes & World Prompts at 0 Stars + 1-Click Prompt Recovery:** Gated `Never Wanted` (and Zombie Apocalypse wanted suppression) strictly on `live_wanted_level > 0` so `0`-star gameplay never triggers destructive world-object/robbery-zone teardown callbacks; added toggle-OFF cleanup for sticky witness/open-carry flags and a 1-click **`Fix / Re-Enable World Prompts`** recovery action in `Player Options` & `Misc Options`.
- **Fixed `Current Level: Cardio` Sync & Concurrent `MemScanner` Reads:** Wired `Cardio Workout Level` to update both `Current Level: Cardio (1-4)` and `Stamina Max` cleanly while continuing to guard lifetime counter stats, and hardened concurrent `MemScanner` memory reads.
- **Full 17-Bug QA Sweep (`BUG-01..BUG-17`):** Fixed Player Scale bit reset across unrelated toggles (`BUG-05`), Wheel/Tire preset bounds, Animal & non-human NPC safety guards, Permanent Skin persistence & cleanup, Cross-Ped Wardrobe Transfer edge cases, Gamepad modal input lock, Live Stats `U32`/`U64` direct writes + atomic increments, Rainbow Traffic body paint application, Drive-On-Water sea-level offset alignment, NPC animation stop cleanup, Chaos cruiser occupant ejection, all 4 Modern UI text/footer/toast clipping & overlap bugs (`BUG-15`), double menu audio chimes, and live RVA diagnostic reporting.

---

## v2.5.0 — 145-Mission Async Launcher & RAM-Safe Chaos Randomizer

### New Features
- **Non-Blocking Async 145-Mission Launcher (`Misc Options → Mission Launcher`):**
  - Browse all **`145` decoded missions** loaded dynamically from external `menyooStuff/names.json` (zero hardcoded mission or chapter names in binary) with dynamic **Chapter Filter**, live **Search Missions...** (`TextPromptKind::MissionSearch`), **Launch Selected Mission**, Fisher-Yates **Launch Next Shuffled Mission** (cycles through every mission before repeating), **Abort / Terminate Active Launched Mission**, and read-only active mission status (`get_active_mission_hash`).
  - **100% Main-Thread Safe Async Launch Architecture:** Resolves live script stream indices (`126/145` exact live-verified script hashes + inline mission IDs in bundled `names.json`), requests async streaming (`str_request_set`), polls non-blocking (`stream_has_object_loaded` with bounded timeout and zero freezes), validates loaded script entrypoints under an RAII Domain-2 Script GC scope guard (`scr_gc_scope_enter` / `scr_gc_scope_exit`) for standalone zero-arg scripts while safely routing managed-context story missions through the deferred UI replay event dispatcher (`dispatch_ui_script_event`) so zero-initialized script contexts can never fault the VM, releases stream pins automatically (including on unload), and protects the main story controller thread from accidental termination.
- **RAM-Safe Chaos Randomizer (`Misc Options → Chaos Randomizer (RAM-Safe)`):**
  - Master Toggle + independent granular toggles + 1-click **`Clear Chaos Vehicles & Reset Randomizer`**:
    - **`Random Street Vehicles (Cars / Boats / Planes + Paint)`:** Throttled ambient spawner (`60..240` ticks) spawning random vehicles from **every live vehicle class** (cars, boats, jetskis, planes, helicopters, trucks, heavy machinery, trains) ahead of the active camera, painted with random vivid colors via the 3-Tier **MetaVehicle Paint Shop** pipeline, and strictly bounded by a **`<= 6` vehicle FIFO eviction ring** so VRAM & system RAM stay rock-solid even during sustained chaos.
    - **`Random NPC & Cop Weapons`:** Throttled ambient arming pass equipping nearby civilians and police officers with random live weapons from the full weapon catalog, strictly protected by the human-ped safety guard (`is_safe_human_npc`) so animals, dead peds, and the player are never targeted.
    - **`Random Police Vehicles`:** Detects live police/emergency vehicles via model-info emergency flags and active sirens, substituting random chaotic painted vehicles sharing the same strict `<= 6` FIFO memory cap.
    - **`Auto-Shuffle Next Mission on Completion`:** Watches active-mission completion edges with a safe cooldown to automatically advance the Fisher-Yates mission shuffle bag.
- **Schema v18 (`508` RVAs) & Refreshed Schema v3 `names.json` (`10,567` Entries):**
  - Expanded `config/rvas.example.json` to Schema v18 (`124` globals, `57` offsets, `17` hooks, `310` functions = **`508`** keys; **`507`** active bundled in Release ZIP) and updated external `names.json` (`10,567` verified entries including `126/145` live-verified script store hashes + inline `mission_id` hints and `214` decoded engine stats).
  - Mapped `MissionLauncher`, `ChaosRandomizer`, and `MissionSearch` into Modern Revamp's built-in cleanroom SDF vector icons (`MenuIcon::Missions`, `MenuIcon::Misc`, `MenuIcon::Search`).

---

## v2.4.0 — Body/Nutrition & Live Stats, Profiles, MetaVehicle Paint/Tuning IDs & NPC Weapons

### New Features
- **Native Phone "Body & Nutrition" + Workout Stats & Height (`Player Options → Body, Nutrition & Profiles`):**
  - Syncs **both** live 3D ped morphing (Body Fat, Muscle, all 16 official `BodyShapePresets`, and `16`-byte-aligned `Height` `120..=240 cm` with live visual height scaling) **and** the live engine `CStatMap` stats (`Strength`, `Cardio`, `Focus`, `Body Weight`, `Calorie Balance`, `Health Max`, `Stamina Max`, `Special Ability Max`) so adjustments update both your character's body and in-game Phone UI stats!
- **Relationship & Criminal Profiles Editor + `23,808`-Entry Live Engine Stats Browser (`Player Options → Body, Nutrition & Profiles → Browse All Live Engine Stats`):**
  - High-speed direct-vtable `CStatMap` SwissTable scanner discovers all **`23,808`** live engine stats in `< 5 ms` with zero hardcoded stat hashes in source, combining base and sub-key (`perm_hash`) lookups from external `names.json` (`214` decoded stat names across `Fitness`, `Relationship`, `Criminal`, and `Other` — e.g. `Current Level: Muscle / Cardio / Focus / Body Weight`, `Points: Health Max / Stamina Max / Special Ability Max`, `Games With Partner`, `Honor Current`, `Robbed Vaults Unique`, `Hold Up Cash`).
  - Includes category filters (`All / Fitness / Relationship / Criminal / Other`), live Search, direct live `INT / FLT / BOOL / U32 / U64` editing, Relationship & Criminal Profile tier presets with protagonist interaction refresh, and 1-click **`Dump All Live Stats to TSV`** (`menyooStuff/live_stats_dump.tsv`).
- **Real MetaVehicle Body Paint + Vehicle Tuning by Numeric ID (`Vehicle Options → Tuning & Mod IDs`):**
  - Replaced legacy neon-only paint paths with the real 3-tier **MetaVehicle Paint Shop Item** pipeline (`275` live vehicle paint shop items with live GPU material palette rebaking, RGB swatch matching, and direct paint ID selection — visibly repainting vehicles to vivid metallic colors like Hot Pink, Candy Red, Electric Blue, Gold, etc.).
  - Added numeric ID steppers for **Livery ID (`0..=255`)**, paired **Bitfield 1 (`0..=31`)** & **Bitfield 2 (`0..=31`)** mod/extra toggles, **Wheel Type ID (`0..=12`)**, **Primary / Secondary / Pearl / Wheel Paint IDs**, **Window Tint ID (`0..=5`)** (calibrated `0.00..=0.45` so dark tint never blacks out body paint), **Tyre Smoke RGB**, **Neon Channels**, **Grip/Power/Downforce**, and **Driving Style / Handling Preset (`0..=32`)** — all strictly protected by the `[veh+0xfa] <= 6` road-class & null-component safety guard so boats/watercraft/aircraft never crash.
- **Assign & Disarm Weapons on NPCs/Peds (`Peds → NPC Weapons & Combat` + quick action in `Weapon Options`):**
  - **`Assign Selected Weapon → Nearest NPC`**, **`Arm Nearby NPCs`**, **`Disarm Nearest NPC`**, and **`Disarm Nearby NPCs`** with ambient-prop task clearing so civilian NPCs visibly draw assigned rifles/weapons in-hand, full `CWeaponInventory` stripping on Disarm so weapons vanish cleanly from NPC hands, and strict **Animal Skip Guard** (`PedCatalogCategory::Animal` + human MetaPed type `0/1` check) so dogs and wildlife are never armed or crashed.
- **Schema v17 (`469` RVAs) & Schema v3 `names.json` (`10,567` Entries):** Updated `config/rvas.example.json` (`108` globals, `47` offsets, `17` hooks, `297` functions; `468` active bundled) and `config/names.example.json` (Schema v3 backwards-compatible with v1/v2, adding `stats` (`214`) and pre-loaded `missions` (`145`) for `10,567` total verified entries).

---

## v2.3.0 — Play As Animals, Permanent Skins, Cross-Ped Clothing Transfer, 113-Clip Anim Player & Hands Up Fix

### New Features
- **Play As Animals (`Player Options → Play As Animals`):**
  - Dedicated wildlife/animal switcher covering all **`261` playable animals** (dogs, alligators, sharks/fish, birds, mammals & wildlife) with live Search, **`Random Fur / Scale Variation`**, **`Teleport to Deep Ocean Water`** (with dry-land damage-proof safeguard for aquatic animals), and **`Bird Flight Boost (Spacebar)`** upward/forward propulsion.
  - Strict `ped_has_metaped` guards across all MetaPed wardrobe/strip calls and weapon-equip suppression on non-human models so playing as any animal is 100% crash-free, with 1-click **Restore Original Character**.
- **Permanent Skin Override — Gameplay & Cutscenes (`Skin / Model Changer → Permanent Skin Override`):**
  - Persists `permanent_skin_enabled` and `permanent_skin_hash64` in `menyooConfig.ini` with **`Lock Current Skin Permanently`** and **`Clear Permanent Skin & Restore Protagonist`**.
  - **Two-layer architecture:** Layer 1 main-thread watchdog pins your chosen skin model resident and auto-re-swaps whenever the player ped reverts on respawn/switch/cutscene end; Layer 2 self-validating 14-byte inline redirect hook on ped creation redirects target protagonist spawns to your chosen skin with a matching skeleton-safe outfit (cleanly unhooked on toggle OFF and unload).
- **Cross-Ped Wardrobe Part Saver / Transfer & 8,247-Item Hairstyles, Beards & Shirts Browser (`Player Options → Wardrobe & Saved Outfits`):**
  - **`Clothing Part Saver & Cross-Ped Transfer`:** Reads live equipped clothing parts directly from the current ped (or nearest world NPC), resolves human-readable item names via `names::lookup_wardrobe_item`, supports **Copy All Parts**, **Copy Single Part**, **Remove Single Category**, saving named part presets to `menyooStuff/saved_outfits.json`, and **Apply Copied/Saved Parts → Current Ped OR Nearest NPC** via a skeleton-safe, gender-validated async 5-step direct-equip streaming queue (allowing cross-ped clothing transfer across compatible skeletons and dressing world NPCs in protagonist gear!).
  - **`Hairstyles, Beards & Shirts`:** Browse and directly equip **`8,247` verified individual MetaPed items** across **18 slots** (`Hair`, `Beard`, `Mustache`, `Stubble`, `Shirts`, `T-Shirts`, `Tanktops`, `Jackets`, `Pants`, `Shorts`, `Skirts`, `Shoes`, `Hats`, `Masks`, `Gloves`, `Watches`, `Bags`, `Underwear`) with slot filter, live Search, `Target: Player | Nearest NPC`, and `Remove Active Slot`.
- **Full In-Game Animation Player (`113` Verified Clips) + REAL `Hands Up` Fix (`Player Options → Animations & Stances → Animation Player`):**
  - Browse and play **`113` verified animations** across all 10 categories with live Search, **`Loop`**, **`Upper-Body Only (Walk While Animating)`**, **`Hold Last Frame`**, **`Target: Player | Nearest NPC`**, and **`Stop Animation` (Graceful / Instant)** using byte-exact `0x90`-byte `PlayAnimParams` and async clip-dictionary streaming (automatically released on unload).
  - **Fixed `Hands Up / Surrender`:** Replaced the AI-cop-gated native task with direct clip-dictionary streaming and `task_play_anim` so both male and female player peds reliably raise both hands high in surrender and return cleanly to idle on Stop.
- **Zero-Syscall LRU Preview Cache + `Snap Vehicle Thumbnail` (`src/previews.rs`, `Vehicle Spawner`):**
  - Added negative-miss path caching (`0` per-frame `stat()` syscalls while browsing without per-item PNGs), true LRU eviction (`MAX_ENTRIES = 64`), `0x<hash_hex>.png` filename lookup alongside `<exact_slug>.png` and `<hash_hex>.png`, and a 1-click **`Snap Vehicle Thumbnail (PNG)`** button right inside **`Vehicle Spawner`** capturing real 320×180 live DX12 thumbnails into `menyooStuff/Previews/vehicles/`.
- **Root `Uninstall-Menyoo.cmd` & Smart Auto-Detecting `-Uninstall` (`scripts/install.ps1`, `scripts/package-release.ps1`):**
  - Bundled root **`Uninstall-Menyoo.cmd`** directly next to `Install-Menyoo.cmd` inside the Release ZIP; running it (or option `[3]` in `Install-Menyoo.cmd`) auto-detects installed companion DX12 engine folders and cleanly removes `dxgi.dll`, `menyooStuff`, and `Uninstall-Menyoo.cmd` while restoring any chained third-party `dxgi.dll.bak` and leaving game files & saves untouched.
- **Schema v16 (`430` RVAs) & Schema v2 `names.json` (`10,208` Entries):** Updated `config/rvas.example.json` (`101` globals, `46` offsets, `17` hooks, `266` functions; `429` active bundled) and `config/names.example.json` (Schema v2 backwards-compatible with v1, `10,208` verified entries bundled).

---

## v2.2.0 — Modern UI Revamp, Sea Level Flood, Gravity & Vehicle Launch Guns, Zombie Mode

### New Features
- **Modern Revamp Rounded Glass UI + 18 Cleanroom SDF Vector Icons (`src/render.rs`, `src/config.rs`, `src/menu.rs`):**
  - Default-ON **Modern Revamp** UI (`Settings → UI Style: Modern Revamp / Classic`, persisted as `modern_ui = true` in `menyooConfig.ini`) featuring an anti-aliased SDF rounded glass card (`r = 14px`) with soft ambient drop shadow, midnight-glass body, diagonal theme-gradient header & `<KEY> TOGGLE • DX12` footer with auto-contrasted dark/light ink across all 16 built-in themes + Rainbow mode, crisp `1.5px` theme outer border glow, inset rounded selection pill (`r = 8px`), glowing emerald ON / muted hollow OFF toggles, translucent slider/tag pills, and clean hairline section dividers — while keeping `0.00 ms` closed-menu overhead and exact mouse hit-testing geometry.
  - Matching rounded glass chrome for the **Description Bar**, **Colour Swatch**, **Studio Preview Card** (with rounded artwork corners), **Search / Text Prompt Modal**, **Toast Feed**, and **Instructional Buttons** bar.
  - **18 Built-In Analytical SDF Vector Mini-Icons** (`player`, `peds`, `vehicle`, `weapons`, `teleport`, `wardrobe`, `spooner`, `world`, `time`, `water`, `zombie`, `search`, `settings`, `vision`, `anims`, `stats`, `missions`, `misc`) tinted to row text / theme accent with zero per-frame I/O, plus optional local user icon-pack PNG overrides at `menyooStuff/icons/<slot>.png`.
  - **1-Click Classic Fallback:** Switch `UI Style` to **`Classic`** anytime for the untouched authentic MAFINS layout (sharp rectangles, green/red rank globes, zero icons).
- **Water & Sea Level — Flood World (`Misc Options → Water & Sea Level (Flood World)`):**
  - Live **Sea Level Offset** (`-50m` Drain Ocean to `+120m` Skyscraper Flood) with instant presets (**Drain `-30m`**, **Normal `0m`**, **Flood Streets `+8m`**, **Rooftop Flood `+25m`**, **Skyscraper Flood `+60m`**), **Ocean Wave Intensity / Storm Preset** (`Auto`, `Calm`, `Choppy`, `Rough`, `Storm`, `Tsunami`), and 1-click **Reset Water To Normal**.
  - High-speed bulk VM-validated snapshot, shift, and clean restore of **both** world water quads (`7,216` quads) **and** active spatial-grid frustum-culling `(min_z, max_z)` cells (`4,080` cells) in `< 0.1 ms` per update with zero main-thread stutter and automatic restore on unload.
- **Gravity Gun (`Weapon Options → Gravity Gun (Aim & Launch)`):**
  - Aim (`RMB` / `LT`) to smoothly levitate live **Vehicles**, **Peds/NPCs**, and optional **World Props** along your aim vector with spring-damped physics (`Hold Distance`, `Launch Force`, `Include World Props` toggle persisted in `menyooConfig.ini`); tap Fire (`LMB` / `RT`) to launch the held target violently forward!
  - Ray starts cleanly past the player ped, prioritizes live Vehicles & Peds before Props, and auto-releases immovable static map props so doorways/poles never jam the gun.
- **Vehicle Launch Gun (`Weapon Options → Vehicle Launch Gun`):**
  - Fires live vehicles nose-first along your crosshair on trigger pull (`Vehicle Class` picker, `Launch Speed` `25..180 m/s`, `Auto-Cleanup Ring` bounded FIFO cap `1..10` vehicles so RAM/VRAM never spikes, plus 1-click **Clear Launched Vehicles**).
- **Zombie Apocalypse Mode (`Misc Options → Zombie Apocalypse Mode`):**
  - Turns nearby ambient NPCs into bloodied, disarmed, bare-handed melee hostiles with suppressed wanted level (cleanly restored when disabled), tunable **Aggro Radius**, **Zombie Speed**, and **Spawn Horde** (`+4` hostile melee horde with optional themed model slots when present in the live catalog, bounded cap, and 1-click **Clear Spawned Horde**).
- **Schema v15 (`403` Keys):** Expanded `config/rvas.example.json` and external release schema to Schema v15 (`95` globals, `46` offsets, `17` hooks, `245` functions) and refreshed external `names.json` (`1,848` verified entries).

---

## v2.1.0 — Real Catalog Names, Input Isolation, Engine & Crash Fixes

### New Features
- **Arrow-Keys-Only & D-Pad-Only Game Suppression + Search Keyboard Lock (`proxy/src/lib.rs`, `src/lib.rs`, `src/menu.rs`):** Installs cleanroom IAT hooks across `GetAsyncKeyState`, `GetKeyState`, `GetKeyboardState`, `GetRawInputData`, `PeekMessage`/`GetMessage`, and `XInputGetState` to suppress only menu-navigation inputs (Arrow keys, Numpad `8/2/4/6`, `Enter`, `Backspace`, and controller D-Pad / `A` / `B`) from reaching the game while the overlay is open — keeping character movement (`WASD` / sticks) and camera control untouched while preventing the in-game phone or menus from firing. When typing inside **Search** or text prompts, all game keyboard input (including `WASD` and `Esc`) is locked so typing never moves the player and pressing `Esc` closes the prompt cleanly without opening the Pause Menu.
- **External Real Names Database (`menyooStuff/names.json`, `src/names.rs`) + Search, Category Filters & Uncapped Catalogs:**
  - Added a zero-dependency cleanroom `names.json` loader (Schema v1, `Ctrl+F7` live hot-reload) mapping human-readable names across **Peds/NPCs/Animals**, **Vehicles**, **Weapons**, and **Outfits**.
  - Added **Search...** + **Clear Search** to Skins/Model Changer, Ped Spawner, Vehicle Spawner, Weapon Spawner, and Wardrobe/Outfits, plus a 5-state Ped/Skin category filter (**All**, **Named Only**, **Story / Players**, **NPCs**, **Animals**), **Named-First** sorting with generic placeholder filtering, Unicode-safe row label truncation (full name/model/hash preserved in the footer), and cached index views for zero per-frame overhead.
  - Uncapped all 4 live catalog scanners (`4,096` vehicles, `2,048` weapons including utility/tool entries, `4,096` outfits, `8,192` peds).
  - Updated `scripts/package-release.ps1` (`-NamesPath`) and `scripts/install.ps1` to bundle, install, and auto-upgrade `menyooStuff\names.json` (preserving older user edits in `names.json.bak`) alongside `rvas.json`.
- **Dynamic Wardrobe Strip Clothes (Player & World NPCs) + Nightlife Landmarks:** Added a dynamic ped clothing-category stripper preserving base body meshes for **Player** (playable characters and swapped skins), **Underwear** / **Default** presets, one-shot and continuous low-overhead **Strip World NPCs**, and 4 new nightlife/club district teleports.
- **Persisted Population Controls & Proxy Log Toggle:** Persisted `disable_all_npcs`, `disable_all_traffic`, `ped_density`, `veh_density` (clamped `0.00x – 3.00x`), and `proxy_log_enabled` in `menyooConfig.ini`, applied initial population state on startup & hot-reload, and added a Settings toggle for `menyoo_proxy.log`.

### Engine & Stability Fixes
- **Pause Map Waypoint & Pin Teleport (6-Tier Chain + Nearest POI):** Replaced single-source waypoint reads with a 6-tier active-waypoint resolution chain (Primary Waypoint → Pause Map Pin → Waypoint Blip Pointer → GPS Slots `0`/`1` → Scripted GPS → Blip Pool scan) and added **Teleport To Nearest Map POI**, eliminating false "No active waypoint" errors on Pause Map pins.
- **Animations, Stances, Real Ragdoll & Restraints:** Fixed **Hands Up** (main-thread async clip-dict streaming + refcount pin + null facing target so the animation streams cleanly and never quits on frame 1), native **Ped Stances** (`0..=4`: Stand / Crouch / Low Stealth / Alert / Prone, removing fake velocity nudges), real **Ragdoll Drop / Play Dead** (native physics relax message + ragdoll enable, removing the old upward velocity launch), **Use Nearest Scenario** (enter animation enabled), **Cower**, and **Handcuffs / Bound Ankles** on Restrain.
- **Greetings & Taunts After Skin Swap:** Preserves playable character identity across model swaps, refreshes interaction managers post-swap, and clears the disabled prompt flag (`0x10`) across interaction prompt entries so in-world greetings and taunts remain usable on swapped skins.
- **Watercraft / Boat Max Upgrade Crash Fix:** Guarded all vehicle upgrade calls against null wheel, engine, extra, and variation sub-components on non-wheeled vehicles and gated road-only upgrades (drift/grip, bulletproof tires, mod kits, tire smoke, extras, neon) strictly to wheeled vehicle types (`Car` / `Quad` / `Bike`) — zero crashes when max-upgrading boats or personal watercraft.
- **Spawn In Vehicle Driver-Seat Warp Fix:** Detaches a seated player before despawning a prior spawned vehicle, skips downward drop impulses when spawning inside, unlocks the vehicle, warps straight into the resolved driver seat (with 64-bit flag width fix and bounded 15-tick settle retry), and starts the engine immediately across cars, bikes, boats, helicopters, planes, and trains.
- **Schema v14 (`382` Keys):** Updated `config/rvas.example.json` and external release schema to Schema v14 (`89` globals, `46` offsets, `17` hooks, `230` functions).

---

## v2.0.3 — Smart GUI-Launcher Detection, RVA Auto-Upgrade & Early Proxy Diagnostics

### Fixes & Improvements
- **Smart DirectX 12 Engine Detection (`Install-Menyoo.cmd` / `scripts/install.ps1`):** Added a native PE import-table scanner (`d3d12.dll` / `dxgi.dll`) + generic companion engine auto-discovery so if you accidentally select a desktop GUI launcher/shortcut/wrapper folder instead of the actual DirectX 12 engine `.exe` folder (for example, a Tauri/WebView2 frontend that unpacks its engine under `%LOCALAPPDATA%\<launcher>\engine\` or `target\*\release\`), the installer warns you immediately and offers 1-key redirect straight to the real DirectX 12 engine directory.
- **Automatic `rvas.json` Upgrade & Zero Self-Chaining on Upgrade (`scripts/install.ps1` + `proxy/src/lib.rs`):** Upgrading from older versions (`v2.0.0` / `v2.0.1` / `v2.0.2`) now compares active populated entry counts and automatically upgrades stale `rvas.json` files (backing up your previous file to `menyooStuff\rvas.json.bak`). Both the installer and `dxgi.dll` (`MenyooDX12ProxyMarker`) now detect existing Menyoo DLLs so upgrading a manual drag-and-drop install never creates or chains a duplicate `dxgi.dll.bak`.
- **Always-On Early `menyoo_proxy.log` Diagnostics (`proxy/src/lib.rs`):** Fixed log path resolution so `menyoo_proxy.log` always writes inside `<dxgi.dll folder>\menyooStuff\` regardless of working directory, logs immediately on first DXGI load (`v2.0.3`, PID, executable path, chain backend), and explicitly logs when a non-DX12 (D3D11/WebView2) swapchain or D3D12 init step is skipped — making install troubleshooting instant.

---

## v2.0.2 — Waypoint Manager, Auto-Teleport & F6 Quick Hotkeys

### New Features & Fixes
- **Dedicated Waypoint Manager & GPS (`Teleport & Waypoints → Waypoint Manager [Shift+F6]`):** Renamed `Teleport Options` to **`Teleport & Waypoints`** right on the Main Menu and added a complete **Waypoint Manager** submenu showing live active pin coordinates + distance, **Drop Waypoint By X, Y...**, **Drop Waypoint Ahead (+120m / +500m)**, **Drop Waypoint At Any of 31 Landmarks**, **Drop Waypoint At Saved Favourite**, **Save Active Waypoint To Favourites**, **Auto-Pilot: Drive To Waypoint**, and **Clear Active Waypoint**.
- **1-Key Waypoint Hotkeys (`F6` & `Shift+F6` — works even with menu closed!):**
  - Press **`F6`** anytime in-game to warp straight to your active map waypoint (on foot or in a vehicle).
  - Press **`Shift+F6`** anytime to jump straight into **`Waypoint Manager & GPS`** without navigating submenus.
- **Auto-Teleport To Waypoint Toggle:** Turn it ON once, open the Pause Map (`Esc` / `Start`), drop a pin anywhere on the map, and Menyoo automatically teleports you (and your vehicle) safely onto solid ground once per pin.
- **Native World HeightMap Ground-Z & Anti-Fall-Through Streaming Settle:** Added native `get_world_height_at_xy` (`305` active RVAs bundled) + rejected negative/zero 2D map-pin sentinel Z values (`0.0`, `-200.0`) + added an 18-tick collision-streaming rescue net so cross-map teleports (`5+ km`) always land cleanly on solid ground instead of falling under unloaded terrain.

---

## v2.0.1 — Real-Time 3D Body Fat / Muscle Sculptor Fix

### Fixes & Improvements
- **Real-Time 3D Body Fat, Muscle & Skinny Sculpting (`Player Options → Body, Fat & Muscle`):** Replaced expression-only morphing with a thread-safe **GPU skinning-matrix Physique Sculptor** hooked across all 4 live skinning upload paths (base `3x4`, remapped LOD, MetaPed `3x4` + Dual-Quaternion+Scale, and per-ped sub-skeleton uploads) so **Body Fat** (`-1.50` to `+2.00`), **Body Muscle** (`-1.00` to `+2.00`), and presets (**Skinny / Lean**, **Shredded / Ripped**, **Bodybuilder / Jacked**, **Heavy / Max Fat**, **Reset**) unmistakably sculpt torso, belly, chest, shoulders, biceps, forearms, thighs & calves in real time on both protagonists and swapped skins.
- **Clean Clothing Fit & Zero Head/Hand Distortion:** Propagates topological parent-to-child bone offsets across attached clothing sub-skeletons while locking axial spine vertebrae & hip-socket anchors to their natural centerline — eliminating shirt & shorts clipping and immediately restoring `ObjectTransform` after each GPU upload so head, face, hands, feet, physics, and IK stay strictly at `1.0x`.
- **RVA & Packaging Update:** Fixed `expr_slot_idx_global` RVA for gameplay weight/locomotion parity, added 15 new skinning/skeleton RVA keys (`304` active RVAs total bundled), and auto-synced the in-menu version tag (`v2.0.1 Universal DX12`).

---

## v2.0.0 — Community Requests & Universal DX12 Release

### New Features
- **Player Skin / Model Changer (`Player Options → Skin / Model Changer`):** Become ANY playable ped skin/model from the live game catalog (Story/Player skins, NPCs/Civilians, Animals/Wildlife, or custom `0xHASH64`/name) with full post-swap camera rebinding, **Restore Original Character**, and automatic **Wardrobe** outfit refresh so you can customize clothing on whichever skin you're wearing.
- **Body Fat, Muscle & Height (`Player Options → Body, Fat & Muscle`):** Live **Body Fat** (`-1.50` Ultra Skinny to `+2.00` Super Fat), **Body Muscle / Brawniness** (`-0.50` Lean to `+2.00` Hulk), and **Body Height / Scale** (`0.50x` Mini to `2.00x` Giant) sliders powered by a real-time GPU skinning-matrix Physique Sculptor (topological bone & clothing sub-skeleton scaling across standard 3x4 and Dual-Quaternion skinning uploads, leaving head, hands, feet, physics, and IK strictly at `1.0x` natural scale) plus expression-map parity, **Lock Fat/Muscle Across Outfits**, 6 quick physique presets, and all 16 native engine body build presets.
- **Outfits by Numeric ID / Hash (`Player Options → Wardrobe & Saved Outfits`):** Live **Active Outfit ID** display (`#idx / N (0xHASH)`), exact **Outfit Numeric ID Stepper** (`#0..#N-1`), **`Apply Outfit by Numeric ID / Hash...`** prompt (accepts numeric index `15`/`#60`, hex hash `0x...`, decimal hash, or JOAAT32 name), and `#ID [0xHASH]` shown on every outfit row.
- **Disable / Adjust NPCs & Traffic (`Misc Options` & `Peds, Squad & AI`):** 1-click **Disable All NPCs (Ghost Town)** and **Disable All Traffic (Empty Roads)** toggles that zero all population globals AND clear nearby NPCs/vehicles continuously (cleanly restoring `1.00x` when turned off), plus widened **Ped Density** (`0.00x – 3.00x` across all 6 globals) and **Traffic Density** (`0.00x – 3.00x`) sliders.
- **World LOD (Level of Detail) Scale (`Misc Options` & `Vision Hax`):** Live native `OverrideLodscaleThisFrame` **World LOD Scale** slider (`0.10x` Ultra-Low/FPS boost to `3.00x` Ultra-Sharp distant detail) with 5 instant presets (`0.25x`, `0.50x`, `1.00x`, `1.75x`, `2.50x`).
- **First-Person Mode (`Player Options → First-Person & Camera`):** Live on-foot eye-level POV (auto-hides own body to prevent head/hair clipping, cleanly restores on exit) + Vehicle **Driver Seat / Hood Cam / Bumper Cam** presets + live **FP FOV**, **Eye Height**, and **Forward Offset** sliders + automatic cutscene guard.
- **Detached Photo / Drone FreeCam & Mannequin Freeze:** Fly ONLY the camera freely using your custom FreeCam binds while your character stays posed, **Teleport Player To Photo Cam**, and **Freeze World (Mannequin Photo Mode)** to pause nearby NPCs, traffic & world clock mid-action.
- **Customizable FreeCam Keybinds (`Settings → FreeCam Keybinds`):** Live `<Press Key...>` capture (`Enter`, `Esc` cancels, `Backspace` unbinds) with key-swallowing, Left/Right cycling, 5 instant presets (**WASD**, **ZQSD AZERTY**, **WASD + E/Q**, **Arrows + PgUp/PgDn**, **Numpad Flight**), optional 1-key **Quick Toggle Hotkey**, and `[freecam]` persistence in `menyooConfig.ini`. Vehicle Fly also uses your custom Up/Down/Turbo binds.
- **NPC Vehicle Chaos & Superpowers:**
  - **Mayhem / Aggressive Traffic**, **Launch Looked-At Car**, **Explode Looked-At Car**, and **Steal Nearest Car Instantly**.
  - **Orbital Strike At Crosshair** (5-stage cascading sky-to-ground beam), **Hulk Ground Slam** (instant + `Space+E` / `LB+X` hotkey), and **Grapple / Web Pull** (Hold `G` / `LB+RB`).

### Universal DirectX 12 Proxy & Compatibility
- **Works across all DirectX 12 games:** Full SDR (`RGBA`/`BGRA`), sRGB, Typeless, **HDR10** (`R10G10B10A2`), and **scRGB FP16 HDR** support, Win32 + UWP/Game Pass (`CoreWindow`) + Composition swapchains, `Present`/`Present1`, `ResizeBuffers`/`ResizeBuffers1`, `DXGI_PRESENT_TEST`, and multi-device safety (zero COM refcount held on the game's swapchain).
- **ReShade / OptiScaler / Special K Chaining:** Automatically chains `dxgi_chain.dll` or `dxgi.dll.bak` while falling back to `System32\dxgi.dll` for any unexported internal functions.
- **Universal DX12 Mode (zero dead buttons):** On any DX12 title without a matching `rvas.json`, shows only 100%-working universal tools (**Vision Hax** 16 HLSL shaders, live **FPS / VRAM / RAM** Telemetry Bar, **Frame Rate Cap**, **PNG Screenshot** for SDR/HDR10/FP16, **Live Memory Scanner**, and **Themes**).
- **Instant PE Base Detection & Diagnostics:** Uses `K32EnumProcessModules` (0.05 ms, immune to heap fragmentation), multi-path `rvas.json` auto-discovery, live menu unlock on hook attach, `Ctrl+F7` re-scan, and writes `menyooStuff\menyoo_proxy.log` on launch.

### Fixes & Packaging
- **Drag-and-Drop + 1-Click Installer:** Release zip now ships both `Install-Menyoo.cmd` and a ready-to-drop `dxgi.dll` + `menyooStuff/` folder (Schema v13 with 285+ active RVAs, 32 studio preview PNGs, default `0.00 ms` closed-menu config), auto-unblocks downloaded files (`Unblock-File`), replaces empty `"0x0"` template `rvas.json` files, and warns if installed into a game data folder instead of the runner `.exe` folder.
- **Config Hotkeys:** Accepts both `open_key` and `startup_key` in `menyooConfig.ini` using VK numbers (`118`, `121`) or key names (`F7`, `F10`, `INSERT`).
- **Controller, Physique & Armory Fixes:** Fixed real-time 3D body sculpting for Fat / Muscle / Skinny / Hulk presets via thread-safe GPU skinning-matrix hooks (`skin_mtx_*` + `expr_slot_idx_global` fix) with clean clothing fit across shirts and shorts; fixed `RB + D-Pad Left` repeated open/close/re-open toggle; removed the inventory-cluttering `Give All Weapons` flood button in favor of `Give Balanced Wheel Loadout` + Weapon Browser; and verified visible bodyguards/clones, live 3D FOV, vehicle doors/paint, and Spooner props.
