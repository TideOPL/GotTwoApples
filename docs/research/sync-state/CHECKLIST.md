# In-game checks for the unproven parts of NOTES.md

Everything in `NOTES.md` is static analysis. These checks need the game running (LarpCity,
trainer loaded). Each one only **reads** memory or calls a setter on a car/ped you spawned, so a
tester can do them with a small debug overlay or log lines; no co-op session needed unless noted.

How to read a value: entity id = `u32 [ped_or_vehicle + 0x9C]`; call the component getter with it
(RVAs in `rvas-proposed.json` + module base), null-check, then read the field. Log once per second
or on change; do not add per-frame `VirtualQuery`.

| # | Item | What to do | Expected if NOTES.md is right | Record |
|---|---|---|---|---|
| C1 | Crouch / stance | Log `u32 [get_ped_loco_comp(id)+0x14]` and `+0x18` for the player. Stand, press the game's own crouch button, go back up, sprint, enter a car. Then use the trainer's stance option (1–4). | Standing 0; game crouch 1 on both fields (target first, current a moment later); back to 0 on stand/sprint. Trainer stances show 1–4. | Values per action; whether the game's own crouch changes them at all. |
| C2 | Ragdoll nibble | Log `u32 [ped_ragdoll_state_comp(id)+0x4AC] & 0xF` while standing, walking, falling off a ledge, hit by a car, after the trainer's "fall over". | 6 only while ragdolling; other values while upright/getting up. | All values seen and when. |
| C3 | Under water level | Log `f32 [entity_water_comp(id)+0x44]` and `ped_is_swimming` while wading in, swimming on the surface, diving. | 0 on land, rising while wading, 1.0 fully under. Swimming flag on at the surface and under water. | Values per state. |
| C4 | SET_ENTITY_HEALTH flags | On a spawned ped: `set_entity_health_h(&h, max/2, &zero_handle, 0, 0)`, then read back with `entity_get_health_cur_max`. Repeat with health 0. | Health reads back as set; 0 kills. No crash with a zero killer handle. | Read-back value; any side effects (death cam, wanted). |
| C5 | Armour setter | Read `ped_get_total_armour` on the player. Call `ped_set_armour_timed(ped, 10)`, watch armour and the HUD for 15 s. Then `(ped, 0)`. | Static code stores `clock + n*1000` (an expiry), not an amount. Find out what that timer does (armour shown for n seconds? regen delay?). | Total armour and HUD over time. Decide whether armour is worth syncing. |
| C6 | Shooting flag lifetime | Log `byte [ped_shooting_comp(id)+0xE58] & 2` every frame while firing single shots, then holding full auto, then a shotgun. | Set on frames when a shot is fired (maybe for the whole burst). | Frames on per single shot; on/off pattern in full auto. Decide edge-count vs. held. |
| C7 | Headlight state values | In a car, log `byte [get_veh_door_lock_comp(id)+0x60] & 7` and `byte [get_veh_engine_comp(id)+0x278]`, `+0x279`; cycle the lights with the game's button; then call `veh_set_lights_h(&h, 0/1/2)`. | One value per light mode. `SET_VEHICLE_LIGHTS` 1/2 change it. | Value table (off / on / high beam / auto); what modes 0, 1, 2 do. |
| C7b | Door unlock vs. lights | On a police car with the siren on, run the trainer's door unlock (the code that rewrites `get_veh_door_lock_comp+0x60`). | Siren/lights should stay as they were. If they turn off, the unlock code is clobbering the light byte. | Lights/siren before and after. |
| C8 | Horn | As the driver, hold the horn: `ped_is_pressing_horn(player_ped)` true while held (250 ms tail). On a spawned car call `veh_play_horn_for_duration_h(&h, 1000)` and `veh_stop_horn_h(&h)`. | Reader true only while the button is held. Horn sounds ~1 s if the unit is ms. Stop cuts it. | Reader timing; duration unit. |
| C9 | Steering | Drive, log `veh_get_steering_angle_h(&h)` at full left, centre, full right. On a parked spawned car call `veh_set_steer_bias_h(&h, value)` with the logged full-left value every frame, then once. | Getter symmetric around 0 (radians ~±0.6 or ±1.0). Wheels turn on the parked car; check whether a single call sticks or the car resets it. | Range/unit; persistence of the setter with no driver and with an AI driver. |
| C10 | Car health | Crash a car head-on, shoot the fuel tank area, then read engine/petrol/body getters. Call the three setters with 1.0 on the damaged car and 0.3 on a fresh one. | Values 0..1 dropping with damage. Setting 1.0 restores health numbers (dents stay). 0.3 engine makes it smoke. | Values before/after; whether body health includes doors/panels; visual effect of setters. |
| C11 | Seat index | Get in as driver, as front passenger, in the back (where possible); also log while entering/exiting. | −1 driver, 0 front passenger, 1/2 rear; −3 on foot; −2 during enter/exit. | Values per seat. |

After the checks, mark each item in `NOTES.md` as proven (or correct it) and copy the keys the
co-op task will use from `rvas-proposed.json` into the real `rvas.json` files in that task.
