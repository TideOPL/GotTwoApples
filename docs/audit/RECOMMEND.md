# What to cut: a proposal

This is a suggestion, not a decision. The evidence for every line is in [MENU.md](MENU.md) (every menu row, what it calls, a verdict) and [DEAD-CODE.md](DEAD-CODE.md) (code nothing reaches). Line counts are rough estimates from scripts that follow the code. They count only code that would have nothing left using it, so real savings are a little higher.

## The short version

- The menu has **1,107 rows**:
  - **321** are in areas you confirmed work.
  - **634** are wired to real game code but nobody has tried them.
  - **120** are second copies of a row that exists elsewhere.
  - **31** cannot work.
  - **1** is a placeholder.
- The rows that **cannot work** are not broken game calls. Nearly all are left over from the original menyoo-dx12: the menu stores a value, but the part of the program that used it (a lighting override, a game-speed hook, mouse and rumble handling, a frame capture) was never brought over. They have been dead since the fork started.
- The installed `rvas.json` is in good shape. Every key the trainer asks for is there. Only `metaped_bag_body_backpack_m` is 0 that matters: equipping the male backpack probably fails.
- Deleting only what is certain (dead rows, dead code, unused keys) takes out about **2,200 lines** and changes nothing you can see working today. Removing the duplicate rows takes about **290 more**.
- The real bulk is the 634 untried rows, not dead code. Below they are grouped by feature, with sizes, so you can choose per feature: keep, park in Testing, or delete.

## 1. Delete: cannot work or cannot be reached (about 2,200 lines)

None of these do anything today, so removing them cannot break anything.

| What | Rows you'd lose | Lines | Why it's dead |
|---|---|---|---|
| Weather: Mood Presets, Ambient Brightness, the whole Ambient Sky Tint menu, SSAO ×2, Hemisphere Bounce, EMP / Blackout, Reset Lighting | 11 | part of 534 | They feed a lighting override this fork never had |
| Time: Game Speed, Bullet Time On Aim, Bullet Time Scale, Reset Game Speed; Testing > Presets > Golden Hour (and the slow-mo half of the Alt+B hotkey and of Panic Button) | 5 | part of 534 | No game-speed hook exists. World Time Scale (Camera menu) is the one that really works. |
| Camera: PC Mouse-Look Mode, Mouse Sensitivity, Mouse Deadzone, Invert Mouse Y, Auto-Sprint, Disable Rumble, Test Rumble | 7 | part of 534 | Nothing reads these settings |
| Vehicles: Auto-Drive Cruise (RT) | 1 | part of 534 | Nothing reads it. Auto-Pilot: Drive Waypoint is the working one. |
| Weapons: Rapid-Fire Trigger, Rapid-Fire Rate | 2 | part of 534 | Nothing reads them. Engine Rapid Fire (CWeaponInfo) is the working one. |
| HUD: Host PerfMon; Engine Tools: Capture Frame (F8) | 2 | part of 534 | Nothing reads them |
| Weather: Snow Lab ×3 | 3 | part of 534 | Already listed in KNOWN_ISSUES as showing nothing |
| Vehicle Spawner: "Metro Classics (Launch Game to Scan All)" list | 1 group | part of 534 | Placeholder list shown before the scan; selecting a car only shows a toast |
| 8 actions with code but no menu row (Give All Weapons, Geo-Fence joke, Snap Live Preview, ...) | 0 | 160 | Nothing can trigger them |
| 16 game commands nothing sends (old Photo Studio stages, Give Loadout, Wanted Up/Down, Stat Set ×3, ...) | 0 | 386 | Nothing can trigger them |
| 44 functions nothing calls (biggest: an old weapon catalog scanner, 200 lines; an unused title-bar glare effect, 145) | 0 | 664 | Nothing calls them |
| 137 rvas.json keys the code loads but never uses | 0 | ~410 in Rust, plus 137 lines in each rvas json | Never used. They should also come out of the rvas tooling, so they don't come back. |
| The empty `assets/` folder | 0 | 0 | Empty |
| **Total** | **31 rows + 1 placeholder list** | **about 2,200** | |

Two labels promise more than the code does. Fix the text, don't delete:

- "Explosion Type (69-Tag Engine)" has 16 explosion types.
- The Screen Filters description says 16 HLSL filters; there are 9.

## 2. Remove second copies (about 290 lines)

120 rows do exactly what another row does. Each one is listed in MENU.md with a pointer to the original. The biggest clusters:

- **Vehicles**:
  - Bulletproof Tires, Drift Tires, Tire Grip and Engine Power each appear **3 times** (Vehicles, Vehicle Customs, Tuning IDs).
  - The four neon channels appear 3 times.
  - Gravity, gloss, dirt, invincibility, rainbow paint, repair and seatbelt appear twice.
  - Two different headlight / high-beam implementations do the same job.
  - "Driving Style / Handling ID" and "Mod Kit" are the same game call.
- **Player**:
  - Attack / Bite, Speak / Bark and Vocalization appear 3 times (Skin Changer, Play As Animals, Animations).
  - FreeCam, First-Person and Fly Speed appear in both Player and First-Person & Camera.
  - Strip NPCs appears 3 times. Clone Player, Body Fat / Muscle and Inventory appear twice.
- **World**:
  - Time Scale and its four presets appear in both Camera and Time.
  - Reveal Map, Ped Density / No Peds, Freeze World, Ped Riot, Orbital Strike, Launch / Explode Car, and Night Vision / Thermal each appear twice.
- **Weapons**: most of "Fun Gun Mods" repeats the main Weapons menu.
- **Settings vs Testing**: Startup Preset, Description Bar, UI Style, FreeCam Keys and Hot-Reload appear twice.

**Suggestion**: keep one copy, in the menu where people look for it first. A few are deliberate shortcuts (Inventory on the main menu and under Player, for example). Those are your call.

## 3. Untried features: keep, park in Testing, or delete

These rows are wired to real game code and might well work, but nobody has confirmed them. "Lines" is what deleting the feature would remove: its menu, its handlers, its game commands, and helpers nothing else uses. Moving a feature to Testing removes nothing; it only tidies the main menus.

| Feature | Where it is now | Rows | Lines if deleted | Suggestion |
|---|---|---|---|---|
| Body, Nutrition & Profiles (stats browser, relationships, criminal profile, body morphs) | Player | 45 | ~1,290 | Move to Testing. It is the biggest untried block, and Body Fat / Muscle already works from Physique. |
| Peds, Pets & Bodyguards + NPC Weapons & Combat | Player | 47 | ~1,080 | Try once. If it fails, move it to Testing. |
| Vehicle Fuel / Lights / Mods, Tuning & Mod IDs, LSC Mods, Extras & Neon | Vehicles | 63 | ~980 | Move to Testing. Mostly numeric and ID versions of what Vehicle Customs (confirmed) already does. |
| Animations, Stances & Animation Player | Player | 27 | ~510 | Try once, then decide |
| Weapon Fun Mods, Gravity Gun, Vehicle Launch Gun, Attachments | Weapons | 27 | ~510 | Delete Fun Gun Mods (it is mostly copies). Move Gravity Gun, Launch Gun and Attachments to Testing. |
| First-Person & Camera (FP, roll, dolly, time scale), with the 7 dead rows already gone | Player | 29 | ~380 | Keep FreeCam and First-Person (confirmed). Move dolly / roll / tilt to Testing. |
| Mission Launcher | World | 19 | ~360 | Move to Testing |
| Clothing Part Saver & Transfer | Skin Changer > Outfits & Clothing | 10 | ~240 | Move to Testing |
| Tattoo Studio | Skin Changer > Outfits & Clothing | 10 | ~220 | Move to Testing |
| Survival & Cores | Player | 20 | ~140 | Move to Testing |
| World / Misc menu (ped and traffic density, riots, clear area) | World | 17 | (shared code) | Keep. Only 3 rows are copies. |
| Vehicle Doors, Saved Vehicles, Saved Outfits | various | 15 | small | Keep. Small, and they use code that is known to work. |

## 4. Already in Testing: whole-feature cuts (optional, the big ones)

These are already parked. They are separate systems, so each can be removed cleanly if you decide you don't want it.

| Feature | Lines | Notes |
|---|---|---|
| **Plugins** (plugin host, SDK, example plugin, menu) | ~2,800 (plugins.rs 1,409 + SDK 1,025 + example 189 + menu ~190) | Turned off in your installed config (`[plugins] enabled = false`) and the plugins folder is empty. **The clearest candidate for deletion.** |
| **Co-op** (in-game client, server, protocol crate, menu) | ~5,000 (coop.rs 1,372 + tides-server ~1,400 + tides-coop-proto ~1,700 + menu ~340) | The log shows a co-op session did connect (clock and weather sync). Another worker is changing the server and protocol right now. Keep it if co-op is a goal. |
| **Scripts** (script runner + menu) | ~760 | Nothing in the installed folder uses it |
| **Memory Scanner + RVA Inspector** | ~480 | Developer tools. Worth keeping for whoever maintains rvas.json, but could be hidden behind a debug setting. |
| **Water & Sea Level** | ~230 | Untested |
| **Screen Filters, HUD Options, Engine Tools, Presets** | ~290 together | Keep for now. Their dead rows go in section 1 and their copies in section 2. |
| **Universal mode** (menu for other DX12 games) | ~30 | The trainer only targets LarpCity. Safe to delete. |

## 5. Keep as is

The areas you confirmed are solid, and their rows are marked confirmed-working in MENU.md:

- God mode, wanted and stamina
- Skin changer and animals
- Wardrobe and physique
- FreeCam
- Vehicle spawner and customs, ghost car preview
- Teleport
- Weapons
- Weather and time (minus the dead lighting and game-speed rows)
- Object Spooner
- Fun & Chaos (Rainbomizer, Zombies, Chaos)
- Inventory and cash

Settings (themes, colours, fonts, menu position) is untried but small, and shared with everything. Keep it.

## Adding it up

| Choice | Lines removed (about) | Visible change |
|---|---|---|
| Section 1 only (certain dead code) | 2,200 | 31 rows that did nothing, and the placeholder list, disappear |
| + Section 2 (copies) | 2,500 | Menus get shorter; no feature is lost |
| + delete Plugins, Scripts, Universal mode | 6,100 | Features you never turned on disappear |
| + delete the "Move to Testing" features in section 3 instead of moving them | about 10,000 | Untried features disappear |

`src/` is 86,768 lines today. Even the largest choice leaves the trainer at about 88% of its size. Most of the code serves features you use.

Before deleting anything, it would be worth one short in-game session to try the features in section 3. Each gets a yes or no, and the "move or delete" calls become facts instead of guesses.

## Done (2026-12-08, branch `trainer-cleanup`)

`src/` went from **86,768** to **83,836** lines (2,932 fewer). The release build and the workspace tests pass. MENU.md and DEAD-CODE.md above still describe the code before these changes.

**Section 1, deleted** (commit `ef37324`):

- The 31 rows that could not work and the Metro Classics placeholder list, with the settings, state and bridge fields behind them. That includes the Ambient Sky Tint menu and the Alt+B hotkey: Quick Hotkeys are now Alt+H / V / T. The startup preset lost its SSAO line; old preset files still load.
- The 8 actions with no row, the 16 game commands nothing sent, 38 of the 44 functions nothing called, and the bridge fields nothing read.
- The 137 unused rvas keys, from `RvaTable` and `config/rvas.example.json`. The installed rvas.json, which still has them, loads as before (checked against the G:\ copy; new test `rva_table_load_accepts_keys_it_no_longer_parses`).
- Labels fixed: "Explosion Type (16 Types)", and Vision Hax says 9 filter presets.
- Not done: 6 of the 44 unused functions sit in areas kept as they are (co-op `set_peer_entity_ptrs`, server `USAGE`, scripts `run_script_by_name`, plugins `is_enabled`, plugin SDK `log_warn` / `LOG_LEVEL_WARN`). `assets/` was not in the repository (git keeps no empty folders), so there was nothing to delete.

**Section 2, second copies** (commit `99dcc72`): 101 copies removed; 9 more went with Fun Gun Mods.

- Where the audit's "original" was in a menu moving to Testing, the copy in the menu that stays was kept instead: Customs keeps paint gloss, dirt, livery, driving style, window tint and the neon tubes. Physique keeps Body Fat / Muscle. Time keeps World Time Scale and its presets. World keeps Ped Density and No Pedestrians. Fun & Chaos keeps Ped Riot. Weapons keeps the catalog rescan. Settings keeps the startup preset rows and Description Bar.
- Kept as shortcuts (10):
  - Inventory under Player.
  - Restore Original Character and the scan row in Play As Animals.
  - The scan row in Peds.
  - Refresh in the stats browser.
  - The Wardrobe item rows and "Outfits & More".
  - Teleport To Waypoint in the Shift+F6 Waypoint Manager.
  - Spooner Free-Cam Fly.
  - The RVA Inspector reload (an area kept as is).
- Headlights: Fuel, Lights & Mods keeps Headlights / High Beams Override. The LSC "Native" pair called the same game function, so it went with its actions and commands. Neither pair was in a confirmed menu.

**Section 3, moved to Testing** (commit `1d4e65a`). Testing now starts with five areas:

- **Player**: Body, Nutrition & Profiles; Survival & Cores; Animations, Stances & Carry; Peds, Pets & Bodyguards (with NPC Weapons & Combat); Clothing Part Saver & Transfer; Tattoo Studio.
- **Vehicles**: Fuel, Lights & Mods; Tuning & Mod IDs; Dynamic LSC Vehicle Mods; Extras.
- **Weapons**: Gravity Gun; Vehicle Launch Gun; Weapon Attachments; and the three Fun Gun Mods rows found nowhere else (raycast hits, Start World Fire At Crosshair, Extinguish Self & Nearby Fire). Fun Gun Mods itself is deleted.
- **Camera**: camera roll and the keyframe dolly cam. FreeCam, First-Person and Camera FOV stay in First-Person & Camera.
- **World**: Mission Launcher; Water & Sea Level.

The older Testing tools follow under "Tools & Display", unchanged. World / Misc, Vehicle Doors, Saved Vehicles and Saved Outfits stay where they were. All 321 confirmed-working rows are still in the menu, outside Testing; only "Explosion Type" was relabelled.
