# Changelog

All notable updates to **GotTwoApples MP** (standalone multiplayer mod `GotTwoApplesMP.dll`, `gottwoapples-mp-server`, and `gottwoapples-master` server list on branch `mp-v2-seperate`).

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
