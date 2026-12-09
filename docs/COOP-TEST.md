# Co-op test checklist

For two players on the same build. Both install the share zip (or the same `dxgi.dll` and
`GotTwoApples\rvas.json`). After the session, collect `GotTwoApples\GotTwoApples.log` from **both** PCs.
Every co-op line in it starts with `[GotTwoApples] Co-op:`.

Tick each line, or note what you saw instead.

## 0. Connect
- [ ] The host uses **Testing > Online (P2P Co-Op) > Host in Your Game** (or Start Server On This PC). The log shows the address friends join, or why the router port could not be opened.
- [ ] The friend joins. Both logs show `joined ... (co-op v2 ...)`.
- [ ] The two players' time and weather match.

## 1. Moving around
- [ ] Your friend walks, runs and jumps. Their copy moves smoothly, with no rubber-banding.
- [ ] Your friend comes into view. Their copy appears **once**: only one `showing a player` line per appearance.

## 2. Cars
- [ ] Your friend drives. Their car shows up once and follows smoothly.
- [ ] Ride along: press F (pad Y) next to their car. The log says `you ride in car #N, seat 1 (a passenger: the game says so)`. You stay in the passenger seat, your friend keeps driving, and there is no `you now simulate car #N` for the car you ride in.
  - If it says `you were put in that seat` or `you were a passenger in it already` instead, the game's seat could not be read: send the log.
- [ ] Park a car and ride away together more than 200 m. `you now simulate car #X` / `car #X is now simulated by player #2` shows up only once when you pass 150 or 250 m from it, not every second.
- [ ] Spawn your own car, ride far away with your friend and come back. Your car is still there (if not, the log says `your car #N is gone from your game`).
- [ ] Swap cars, park and walk away. Cars never show up twice.
- [ ] If you see `car #X vanished from your game (D m from you ...)`, send the log: the distance tells us when the game cleans cars up.

## 3. Looks
- [ ] A car with custom paint or parts shows their paint on your side. Log: `fitting a player's car ... it looks like theirs`.
- [ ] Your friend changes the paint. Your side updates.
- [ ] Your friend's outfit and extra pieces show on their copy. Log: `the copy wears what they wear`.
- [ ] Your friend takes off a hat. It comes off their copy too.

## 4. What your friend does
- [ ] Crouch with the game's button. The copy crouches.
- [ ] Fall or get hit by a car. The copy ragdolls and gets up with them.
- [ ] Swim, then dive. Log: `is swimming` / `under water`.
- [ ] Get hurt, then die, then respawn. The copy dies too, then comes back.
- [ ] Single shots, full auto, a shotgun. The copy fires for as long as they do.

## 5. Your friend's car
- [ ] Engine off and on.
- [ ] Headlights and high beams, from the game button **and** from the trainer's toggle. Note the `game light state` value for each mode.
- [ ] Siren (police car).
- [ ] Horn: it sounds while held and stops on release.
- [ ] Steering: the front wheels of the copy turn.
- [ ] Crash it: the copy shows damage and smokes at low engine health.

## 6. Shared traffic (Testing > Online > Share Traffic on, for both)
- [ ] Far apart, each of you has your own traffic. The **Traffic** line says `your own (nobody near)`.
- [ ] One of you (B) drives to the other (A) and stops within 80 m. B's log: `traffic: you show player #A's traffic here (yours is hidden)`; A's log: `you own the traffic here`. Within about 3 s, B's own cars and people are gone and A's show up instead.
- [ ] Compare: the same car models and the same people in the same places, moving the same way. People walk, they don't slide.
- [ ] Drive and walk together for a few minutes: no doubled cars, no flashing, parked cars stay parked.
- [ ] A crashes into a traffic car: B sees it move.
- [ ] B gets in the driver's seat of a traffic car: B's log `you took the wheel of traffic car #N`, and A sees B drive it.
- [ ] A drives away (more than 120 m): B takes over the traffic and the street doesn't pop. Come back: A now shows B's traffic.
- [ ] Solo: **Disable Traffic** empties the roads within seconds and brings traffic back when switched off. Same for **Disable NPCs**.
- [ ] Send the line starting `traffic: first look at your traffic` and the `population N` lines: they tell us how the game marks ordinary traffic.
- [ ] If traffic copies disappear on their own, set `traffic_copy_pop = 6` under `[coop]` in the trainer's settings file and try again.
- [ ] Drive fast through the city as the follower: cars show up about 200-260 m out and people about 100-150 m out, with no blinking at the edge.
- [ ] The owner shoots a pedestrian and runs one over: the follower sees them fall dead, and the bodies stay.
- [ ] The owner blows a car up: one explosion on the follower's screen too. If the owner's log never says `your traffic car #K blew up`, send the log.
- [ ] The follower shoots a pedestrian, runs one over, kills a driver and blows a car up: the owner sees the same (`you killed person #N: told player #M` on the follower, `player #F killed your person #K: done here too` on the owner).
- [ ] Police: the owner gets 2-3 stars. The follower sees the owner's cops with the right livery and light bar, sirens on, no flickering.
- [ ] Police: the follower gets stars while following. Their own cops arrive and stay (log: `following: N police units ... kept (never swept)`). If the log says no unit came in 20 s, send it.
- [ ] Police: a normal police patrol near you both looks the same on both screens. A player driving a police car with the lights on shows the same lights on the other screen.
- [ ] Police: the follower shoots one of the owner's cops: they die in the owner's game too.
- [ ] Police: turn **Ignored By Everyone** on (no stars, police ignore you), then off and get stars: cops come again. Same after **Fix / Re-Enable World Prompts**.
- [ ] Send the `Co-op: police:` lines (T2, T3, T4, T6) from both logs.
- Tuning (settings file, `[coop]`): `traffic_radius` (320), `traffic_show_cars` (260), `traffic_show_peds` (150), `traffic_cars` (32), `traffic_peds` (24), `traffic_hz` (10), `traffic_update_hz` (20), `traffic_grace_ms` (1500), `traffic_hits` (1).

## 6b. Smoothness round (ideas from LeonidaMenu's ViceOnline)
Both players need this build, and the host needs this server. Every new feature can be switched off under `[coop]` in the trainer's settings file; press Ctrl + menu key to apply the change without restarting.
- [ ] Solo first: get in a car, then turn on **Testing > Online (P2P Co-Op) > Loopback Test Peer**. Its car drives circles under its own engine. The log shows `Co-op: carinput: copy #N driven by its driver's controls` and `want/got ... thr 35/35 ... won` near every frame.
- [ ] Walking: walk, run, sprint, stop, and turn on the spot near each other. The other player's copy keeps up with no sliding feet and no sudden gait changes, and turns in place. Log every 5 s: `Co-op: walk: players' copies: ... orders/s ... snaps`. Off switch: `loco = false`.
- [ ] Traffic people walk and cross roads without sliding (`Co-op: walk: traffic people` line).
- [ ] Your friend is shown where they are now: little lag behind their real position, and no jumps when updates stutter. If they seem to run ahead of themselves, set `player_ping_lead = 0` or lower `loco_lead_ms`. Off switch: `player_dead_reckoning = false`.
- [ ] Your friend's car: drive straight, corner, brake hard, handbrake turn, reverse, crash. The copy's wheels steer and it moves with its own physics. Log: `want/got` and `won n/m frames` close to all. Off switch: `car_inputs = false`.
- [ ] Ride as a passenger in your friend's car: still driven by their controls, and you never take the wheel. When they get out: `inputs released ... nobody at its wheel any more`.
- [ ] Wanted stars: A gets 3 stars and B stays within 200 m. B gets 3 stars too (`Co-op: police: copied player #A's 3 stars`). Not with Never Wanted on. Setting: `wanted_share_m` (0 = off).
- [ ] As the follower, your own leftover cars and people fade out over about 1 s instead of popping (`started fading out`). Cops and other players never fade. Setting: `traffic_fade_ms`.
- [ ] Traffic sharing off: A kills a pedestrian or wrecks a car; B's nearest matching one dies or wrecks too (`Co-op: life:` lines on both). Setting: `life_events`.

## 7. Trainer
- [ ] FreeCam: hold G or LB+RB to fly. With FreeCam on and not flying, the D-pad, A and B still work in the game.
- [ ] Favorites: press Triangle/Y/F on a row to star it. It appears under Favorites.
- [ ] Reset to Default: press Square/X/R on a changed setting to put it back.
- [ ] The menu still has everything you use; untried features are under **Testing**.

## If the game crashes
Send `logs\play.log.err` as well. A "device removed (0x887A0005)" crash is a GPU crash in larp, not the trainer.
