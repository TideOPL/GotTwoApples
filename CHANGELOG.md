# Changelog

All notable updates to **GotTwoApples MP** (standalone multiplayer mod `GotTwoApplesMP.dll`, `gottwoapples-mp-server`, and `gottwoapples-master` server list on branch `mp-v2-seperate`).

---

## 1.0.2 — 2026-12-12

### What's New

#### Minecraft-Style Chat Commands (`mp`, `mp-server`, `gottwoapples-mp-proto`)
- **Open Chat with `/`:** Pressing `/` (or numpad `/`) opens the chat box with `/` already typed. The game no longer sees the key while you're in a session.
- **Tab Completion:** `Tab` completes command names, player names and keywords. With several matches it fills in their shared start and lists them; pressing `Tab` again cycles through them.
- **Command History:** `Up` / `Down` in the chat box recall your last 50 sent lines (commands and messages). Going past the newest line gives back what you were typing. The chat box footer shows the keys while you type (`ENTER SEND · TAB COMPLETE · UP/DOWN HISTORY · ESC CLOSE`).
- **Commands for Everyone:**
  - `/help`: lists only the commands you can use.
  - `/help <command>`: explains one command and the values it takes, e.g. `/help weather` lists every weather name and `/help time` the time presets. Tab completes the command name.
  - `/list`: shows the players, e.g. `Players (3/8): Tide (host), Andy (OP), Lucia`.
  - `/tp`: teleports you to your map waypoint.
  - `/tp <player>`: teleports you to that player.
  - `/time` and `/weather`: show the current time and weather, e.g. `Current weather: Rain (36) — /weather rain`.
  - `/changemodel <name|category|restore>` (short `/chm`): become another ped, e.g. `/chm mandy`, `/chm jason`, `/chm lucia`. A category (`player`, `story`, `police`, `military`, `emergency`, `gang`, `worker`, `male`, `female`, `other`) picks a random model from it. `/chm restore` gives you your own character and outfit back. Everyone sees your new look. Get out of vehicles first; if a borrowed ped dies you're switched back after 2.5 s.
  - `/vehicle <name|category>` (short `/v`): spawn a vehicle and get in as the driver, e.g. `/v banshee`, `/v police_buffalo`. A category (`super`, `sports`, `classic`, `muscle`, `sedan`, `suv`, `offroad`, `bike`, `van`, `industrial`, `emergency`, `police`, `military`, `taxi`, `boat`, `plane`, `heli`) picks a random vehicle. Police and taxi versions get their livery. Spawning again removes your previous spawned vehicle; in a vehicle, the new one appears 7 m ahead.
  - `/help changemodel <category>` and `/help vehicle <category>` list every name in a category, a page at a time (`/help chm police 2`). Tab completes categories and names.
- **Host & OP Commands:**
  - `/tp <player> <player>`: moves the first player to the second.
  - `/tp @a [player]`: moves everyone to that player, or to your waypoint. `all` and `*` work the same as `@a`, for keyboards where `@` is awkward.
  - `/time set <day|noon|night|midnight|HH:MM>`
  - `/weather <name|reset|17-167>`: names include `clear`, `sunny`, `cloudy`, `overcast`, `fog`, `thickfog`, `seafog`, `haze`, `drizzle`, `showers`, `rain`, `heavyrain`, `thunder`, `lightning`, `thunderstorm`, `tropicalstorm`, `hurricane`, `hail` and `sandstorm` (Tab lists them all). Seasonal and mission weathers work by their game name, e.g. `/weather shower_w`.
  - `/kick <player> [reason]`: the host and yourself can't be kicked.
- **Operators:**
  - The host can give players OP with `/op <player>` and remove it with `/deop <player>`. A dedicated server's console has `op` and `deop` too.
  - OP status shows as `(OP)` in `/list` and on the Players page.
  - OPs are cleared when the host leaves a dedicated server, and OP isn't kept when a player rejoins.
- **Server-Side Permission Checks:** Admin commands go through the server, which checks the sender is the host or an OP, so a modified client can't skip the check. Servers without chat-command support (older than this build) tell the player the command isn't supported yet.

#### Waypoint Teleports (`crates/gottwoapples-game`, `mp`)
- **Finds Your Waypoint Reliably:** `/tp` now reads the map waypoint from every place the game can keep it (the waypoint, map marker, pins, GPS route and routed blips) instead of saying "Set a waypoint on the map first".
- **Lands on the Ground:** Teleports use the waypoint's own ground height and put you 1.2 m above it. Before, a rough world height estimate placed players up to ~30 m in the air, so they could die from the fall. If the ground hasn't loaded yet and you fall through, you're put back once.

#### UI Scale & Sharper Text (`crates/gottwoapples-mp-ui`, `mp`)
- **UI Scale Setting:**
  - New **Settings → UI Scale** choice (`50%` to `200%`, default **125%**), saved as `ui_scale` in `mp.ini`.
  - It multiplies on top of the automatic resolution scale (screen height ÷ 1080) and resizes the menu, HUD, chat and nameplates straight away.
- **Sharp Text at 1440p & 4K:**
  - Segoe UI is now baked at 24, 32 and 44 px as well as 14 and 18 px, and each text size is drawn from the closest one.
  - 1440p and 4K text used to be the 18 px font stretched up, which looked soft. 1080p text is unchanged.
  - The glyph atlas grows from `256 × 128` (32 KiB) to `1024 × 512` (512 KiB).

#### Named Weathers (`crates/gottwoapples-game`, `mp`)
- **167 of the game's 168 weather types named:** matched by name hash between the game's live weather table and Kerosene's weather list (see `docs/research/weather-types.md`).
- **Looked Up at Run Time:** `/weather <name>` finds the name in the game's own weather table, so it keeps working if a game update moves the IDs.

#### Model Changer & Vehicle Spawner (`crates/gottwoapples-game`, `mp`)
- **Model Keys From Names:** model names are turned into the game's 64-bit model key (MurmurHash3), so any ped or vehicle model name works, listed or not. 2,226 ped models and 317 vehicles are listed with categories (from Kerosene's lists; animals, trailers and trains left out).
- **Player Model Swap:** a port of the old GotTwoApples Trainer's skin swap (`change_player_ped` and its post-swap refreshes). Nothing new is sent over the network: other players' copies of you already follow your model.
- **Own Vehicle Spawns:** `/vehicle` spawns go through the vehicle sync's own spawner with a reserved tag, so they're never mistaken for another player's car. Your spawned car isn't damage-proof, and it syncs to others like any car you drive.
- See `docs/research/model-swap.md`.

#### Version
- `MP_VERSION` is now **1.0.2**. 1.0.1 and 1.0.2 players can still join each other's games, but older clients don't get the new commands.

### Known Issues

- **Other Models:** Some story interactions only work as Jason or Lucia, and getting in as a passenger can fail with other models. Not every listed ped exists in this game build: a missing one says so, and a random pick tries another.

- **Waypoints Without a Height:** If a waypoint has no ground height of its own, the teleport falls back to the rough world height estimate, so a high landing is still possible.
- **ViceHook Console on UK Keyboards:** With Kerosene loaded, the `'` / `@` key also opens the ViceHook console (its console key can't be changed). Use `/tp all` instead of `/tp @a`, or switch Windows to the US keyboard layout while playing.

---

## MP v2 (`mp-v2-seperate`) — 2026-12-11

### What's New

#### Revamped F11 UI & Server Browser (`crates/gottwoapples-mp-ui`, `mp`)
- **Modern F11 Interface:** Clean dark translucent panels, uppercase headers with breadcrumb subtitles, inverted high-contrast selection bars with crisp unshadowed dark text, hairline row dividers, and context-aware footer key hints.
- **Tabular Server Browser:** Dedicated `NAME`, `PLAYERS`, and `PING` / transport columns with two-line rows showing host name, **Cloudflare Tunnel** / **Direct** badge, region, `FULL` status, version mismatch tags, 4-bar signal indicator, and a right-side join indicator.
- **Auto-Close on Join:** Selecting a server from the Server Browser automatically closes the F11 menu for a fluid transition into the session.
- **Customizable On-Screen Placement:** Added **Menu Position** (`Top-Left`, `Top-Center`, `Top-Right`, `Left`, `Center`, `Right`, `Bottom-Left`, `Bottom-Center`, `Bottom-Right`) and **Menu X / Y Offset** (`-40%` to `+40%` in `5%` steps, defaulting to **Left / -25%**), persisted in `mp.ini`. Chat overlay automatically repositions so right-anchored or centered menus never clip chat off-screen.
- **Expanded Renderer Capacity:** Increased `MAX_QUADS` from `512` to `2048` (`256 KiB` persistently mapped upload ring) while keeping a single `DrawInstanced` D3D12 pass with zero work when idle.

#### Networking, Hosting & Server List (`mp`, `mp-server`, `master`)
- **Standalone MP Mod (`GotTwoApplesMP.dll`):** Runs independently from `mods\` with the v3 session protocol (`UDP` + bundled **Cloudflare Tunnel** `wss://` relay via `cloudflared.exe`, enabled by default to hide host IPs).
- **Public Server Browser & Master Service (`master`, `mp-server`):** Heartbeat registration and `/v1/servers` public listing support (`servers.hykits.club`), with Docker / Caddy deployment support for 24/7 dedicated `gottwoapples-mp-server` instances.

#### Gameplay, Player, Vehicle & World Sync (`mp/src/sync`, `crates/gottwoapples-game`)
- **Player Sync:** 30 Hz state sync with 100 ms interpolation, standing jump & climb/vault animations, live player model & additive outfit sync (fixing invisible remote copies), and passenger/seat resolution.
- **Vehicle Sync:** Network IDs, driver takeover, projective velocity blending, 3D aircraft sync, headlights, high beams, brake lights, indicators, doors (including post-exit door shut), siren/horn/engine, and vehicle radio station/track sync.
- **World & Session Protection:** Host-driven time-of-day and weather sync (`world_env`), **Empty World** ambient traffic/pedestrian clearing (on by default, preserving MP copies and your last 3 vehicles), HookHub v1.1 protected-entity sharing, and MissionLock blip/autosave management.
- **Social & Controls:** In-game text **Chat** (default `]`), floating player nameplates, map-wide player blips, **Players** roster page with host kick, and rebindable Menu (`F11`), Chat (`]`), and controller toggle chords (`RB + D-pad Right` default).

### Known Issues & Currently Working On

- **Pre-Join Server Browser Ping:** The master `/v1/servers` listing does not measure per-server RTT prior to connecting; Server Browser rows currently display transport (`TUNNEL` / `UDP`) until connected, after which live RTT appears on the HUD and Players list.
- **Mid-Mission Detection Check:** The unverified mid-mission native check currently logs diagnostics instead of refusing sessions in free roam while native verification continues.
- **Long-Range Player Blips:** When a remote player is outside ped streaming range, their map blip falls back to last-known synced coordinates until their ped streams back in.
- **Build / Protocol Compatibility:** Hosts, dedicated `gottwoapples-mp-server` instances, and clients must run compatible `v3` protocol / `MP_VERSION` builds.
- **Game & Loader Target:** Targets GTA VI Xbox `1.0.2.1` under LarpCity (requires `LARP_TRAINER=1` in `bin\launch.ps1` for controller button interception).

---

## 1.0.0 — 2026-12-09 — Initial Open-Source Release

- Initial public open-source release under `GPL-3.0-or-later`.
- Unified **GotTwoApples** branding and configuration layout.
