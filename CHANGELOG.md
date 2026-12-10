# Changelog

All notable updates to **GotTwoApples** (`dxgi.dll` universal DirectX 12 overlay + cleanroom trainer + co-op).

## 1.1.0 — 2026-12-10 — Cloudflare Tunnels (IP-private co-op) & header version badge

### Co-Op Networking
- **Bundled Cloudflare Tunnels (`server/src/ws.rs`, `server/src/tunnel.rs`, `src/coop/ws_client.rs`, `src/coop.rs`):**
  - Added a zero-dependency loopback RFC 6455 WebSocket hub (`127.0.0.1:0`, `TCP_NODELAY`) and `cloudflared.exe` supervisor (attached to a Win32 Job Object with `CREATE_NO_WINDOW`) so hosts can share a free zero-account `https://<random>.trycloudflare.com` link without revealing their public IPv4/IPv6 or forwarding router ports.
  - Added a non-blocking WinHTTP `wss://` client in `dxgi.dll` so joining friends need zero extra software; LAN/UDP peers and Cloudflare Tunnel WSS peers can play together in the same lobby simultaneously.
  - Added optional Named Cloudflare Tunnel support (`tunnel_token` / `tunnel_url` in `gottwoapples-server.ini`), `--tunnel` / `--no-tunnel` CLI flags, and automatic UPnP suppression when tunneling.
  - Added **Cloudflare Tunnel (Hide IP)** toggle, **Copy Address to Clipboard**, 128-character server address prompts, `Ctrl+V` paste, and `Ctrl+Backspace` clear in **Testing → Online (P2P Co-Op)**.
  - Updated `scripts/make-share-zip.ps1` and `scripts/share/install.ps1` to bundle SHA-256-verified `cloudflared.exe` (`Apache-2.0`) alongside `LICENSES/Apache-2.0-cloudflared.txt`.

### UI
- **Top-right menu version badge (`src/render.rs`):** Displays the trainer version (`V1.1.0`) in the top-right corner of the menu header across both Modern Revamp and Classic themes.

---

## 1.0.1 — 2026-12-09 — menu cleanup & Red Hulk highlight

### Menu & UI
- **Red Hulk label color (`src/menu.rs`, `src/render.rs`):** Added per-item `label_colour` support to both Modern and Classic renderers (with automatic contrast darkening on light selection highlights) and highlighted the **Red Hulk** toggle in red under **Fun & Chaos**.
- **Superpowers menu reorganization (`src/menu.rs`):**
  - Moved Superpowers (**Orbital Strike At Crosshair**, **Breathe Fire**, **Ghost Rider Mode**, **Player Forcefield Aura**, **PTFX Hand Flame Trails**, **Player Opacity (Alpha)**, **Ignite Self**, **Ignite Nearby Enemies**, **Parachute Glide Mode**, and **Scuba / Deep Dive Mode**) from **Player** to **Fun & Chaos**.
  - Moved **Ground Slam** (renamed from *Hulk Ground Slam Now*), **Slam Hotkey (Space+E / LB+X)** (renamed from *Hulk Slam Hotkey*), and **Player Scale (Tiny..Giant)** into **Testing → Player** under `---Experimental Powers & Scale---`, and updated the Ground Slam toast text to match.
  - Kept **Sky-Launch + Parachute (+180m)** under **Player**.

---

## 1.0.0 — 2026-12-09 — first public release

Initial public open-source release of **GotTwoApples** under `GPL-3.0-or-later`.

### Naming & Packaging
- Unified display branding as **GotTwoApples** across the menu title, shop banners, HUD/server-info, toasts, `[GotTwoApples]` log prefix, installer/uninstaller windows, and server console. The default co-op server name is `GotTwoApples Server`.
- Data folder is `bin\GotTwoApples\`, settings file is `GotTwoApples.ini`, and log file is `GotTwoApples.log` (`GotTwoApples.prev.log`).
- Dedicated server package/binary is `gottwoapples-server` (`gottwoapples_server` lib, `gottwoapples-server.exe`, `gottwoapples-server.ini`, plus `gottwoapples-bots`), and the shared wire protocol crate is `gottwoapples-coop-proto` (`crates/gottwoapples-coop-proto`).
- Share zip installer/uninstaller from `scripts/make-share-zip.ps1` are `Install GotTwoApples.cmd` / `Uninstall GotTwoApples.cmd`, producing `GotTwoApples-<date>.zip` in `..\GotTwoApples-share`.
- Bot test environment override is `GOTTWOAPPLES_BOTS_EXTRA`.
- Upstream `menyoo-dx12` internals keep their names (`menyoo-dx12`, `menyoo-plugin-sdk`, `MENYOO_*` env vars, `dxgi.dll`, plugin ABI).

### Migration
- On first start, legacy `bin\menyooStuff\` (or earlier pre-release folders) is automatically migrated to `bin\GotTwoApples\` and logged once to `GotTwoApples.log`.
- `Install GotTwoApples.cmd` automatically migrates older installs while keeping user configs and saves, and `Uninstall GotTwoApples.cmd` cleans up binaries cleanly.

---

## Pre-1.0.0 — Initial GotTwoApples Fork & Co-Op

GotTwoApples was forked from `menyoo-dx12` and tailored to what works on LarpCity.

### Setup & Installer
- Data folder `menyooStuff` became `GotTwoApples`, settings `menyooConfig.ini` became `GotTwoApples.ini`, and the log became `GotTwoApples.log`.
- Added `Install GotTwoApples.cmd` and `Uninstall GotTwoApples.cmd` (built by `scripts/make-share-zip.ps1`), which locate the LarpCity folder, back up any `dxgi.dll` they replace, and enable `LARP_TRAINER` in `bin\launch.ps1`.

### Removed
- Menu sounds, joke menu items, and AI-made category preview images. A preview card now shows only for an exact per-item picture.
- Old docs art: `hero.svg`, `architecture.svg`, and old UI screenshots.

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

### Co-op
- Added `gottwoapples-coop-proto` crate holding the packet format used by both the trainer and the server.
- Added dedicated server, `gottwoapples-server.exe`, with a console, `gottwoapples-server.ini`, IPv4 and IPv6, and an end-to-end test.
- Synced: time and weather, player positions, cars and the weapon in hand, plus actions (aiming, jumping, melee, ragdoll, emotes, walk style) and clothing and car mods.
- Everyone, the server included, must run the same build.
