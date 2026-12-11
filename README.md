# GotTwoApples `v1.1.0`

An open-source DirectX 12 trainer menu and experimental free-roam co-op mod for the Xbox Series game build `1.0.2.1` running on PC under **LarpCity** (`larp.exe`).

GotTwoApples loads as a drop-in `dxgi.dll` proxy next to `larp.exe`, renders its in-game overlay directly over DX12, and includes an optional standalone UDP co-op server (`gottwoapples-server.exe`).

> **Disclaimer**
> - GotTwoApples is an **unofficial fan project**. It is **not** affiliated with, endorsed by, or associated with Rockstar Games or Take-Two Interactive.
> - This repository **contains no game files, game assets, or copyrighted game disassembly**.
> - You **must legitimately own the game**. Do not ask for or share instructions, keys, or links for obtaining the game, console dumps, or copyrighted files.
> - **Do not use GotTwoApples to harm, harass, or grief other players.**

---

## Features

### Trainer Menu (Single-Player)
- **Player:** god mode, wanted level controls, stamina, player model & animal switcher, category-based Wardrobe (with live character camera), physique & body options.
- **Vehicles:** live vehicle spawner with optional 320×180 preview cards, Vehicle Customs (paint, presets, mods, neons), tracker-free spawns with keys.
- **Teleport, Weapons, Inventory & Cash, Weather, Time.**
- **World, Object Spooner, Fun & Chaos** (Rainbomizer, Zombies, Chaos options).
- **FreeCam:** fly with Left Stick / WASD, look with Right Stick / Mouse, up/down with RT/LT or E/Q, fast/slow with L3/R3 or Shift/Ctrl, roll with Z/C.
- **Settings & Customization:** custom menu hotkey, themes, fonts, translations, favorites, and quick reset-to-default.
- **Testing submenu (Experimental):** newer or less-tested trainer tools and the Online Co-op menu live under **Testing** until verified in-game.

### Free-Roam Co-Op *(Experimental)*
Available under **Testing > Online (P2P Co-Op)**. One player hosts a server (either in-game or via standalone `gottwoapples-server.exe`) and friends connect either through a bundled **Cloudflare Tunnel** (`https://<random>.trycloudflare.com`, default ON — hides the host's public IP with zero port forwarding) or directly over UDP.

- **Working / under active tuning:** time & weather sync, player positions & on-foot locomotion, vehicles & riding along as a passenger, held weapon, vehicle lights/sirens/horn/steering/inputs, vehicle and ped looks, and shared ambient traffic/police *(experimental — expect occasional desync and ongoing tuning)*.
- **Version lock:** every player and the server must run the **same GotTwoApples build**; mismatched builds ignore newer sync fields.

---

## Requirements

- **OS:** Windows 10/11 (64-bit)
- **Game environment:** LarpCity (`larp.exe`) running the Xbox game build `1.0.2.1`
- **Building from source (optional):** Rust `1.88+` with the **MSVC** target toolchain (`stable-x86_64-pc-windows-msvc`) — the GNU toolchain will not link.

---

## Installation (Share Zip)

1. Download `GotTwoApples-1.1.0.zip` from [Releases](https://github.com/TideOPL/GotTwoApples/releases/latest) (or build `GotTwoApples-<date>.zip`) and extract it anywhere (your LarpCity folder is convenient).
2. Close the game and `gottwoapples-server.exe` if running.
3. Double-click **`Install GotTwoApples.cmd`**:
   - Locates your `<LarpCity folder>\bin\larp.exe` (or prompts you to pick it).
   - Backs up any existing non-GotTwoApples `dxgi.dll` to `bin\GotTwoApples-backup\`.
   - Installs `dxgi.dll` into `bin\` and data files into `bin\GotTwoApples\`.
   - Migrates an older `bin\TidesTrainer\` or `bin\menyooStuff\` folder automatically.
   - Adds `$env:LARP_TRAINER = '1'` to `bin\launch.ps1` if missing (required for controller menu input).
4. Launch the game normally and press **F7** (or **RB + D-pad Left** / **R1 + Left**).

To uninstall, double-click **`Uninstall GotTwoApples.cmd`**. See [docs/INSTALL.md](docs/INSTALL.md) for the full installed directory layout.

---

## Controls

| Action | Keyboard | Controller |
|---|---|---|
| Open / close menu | `F7` (configurable) | `RB + D-pad Left` (`R1 + Left` on PlayStation) |
| Navigate | Arrow keys | D-pad |
| Select / Back | `Enter` / `Backspace` | `A` / `B` |
| Page up / down | `Page Up` / `Page Down` | `LB` / `RB` |
| Favorite / Reset item | `F` / `R` | `Y` / `X` (`Triangle` / `Square`) |
| Hot-reload config & RVAs | `Ctrl + F7` | — |

---

## Co-Op Server Setup *(Experimental)*

You can host either directly inside the menu (**Testing > Online (P2P Co-Op) > Host in Your Game**) or as a standalone console server by running `<LarpCity folder>\bin\GotTwoApples\gottwoapples-server.exe` (type `help` in the server console for commands).

1. **Private IP Hosting via Cloudflare Tunnel (Default):**
   - Release packages bundle `cloudflared.exe` (Apache-2.0) in `bin\GotTwoApples\`.
   - With **`Cloudflare Tunnel (Hide IP)` ON** (`tunnel = true` in `gottwoapples-server.ini`), the server opens a free zero-account `https://<random>.trycloudflare.com` tunnel over WebSockets — **your public IPv4/IPv6 is never exposed, UPnP is skipped, and no router port forwarding is required** (even behind CGNAT).
   - Click **Copy Address to Clipboard** in the Online menu (or copy the link from the server console) and send it to friends.
   - Joining friends open **Testing > Online (P2P Co-Op) > Join Server...**, press **`Ctrl+Backspace`** to clear, **`Ctrl+V`** to paste the `trycloudflare.com` link, and press **Enter** (no extra software needed on the client).
2. **Direct UDP / LAN Hosting (Optional, Lowest Latency):**
   - Turn **Cloudflare Tunnel (Hide IP)** OFF (or set `tunnel = false` under `[network]` in `gottwoapples-server.ini` / pass `--no-tunnel`).
   - GotTwoApples then attempts **UPnP** automatic port mapping, or you can forward **UDP port `7788`** manually and allow UDP through Windows Firewall.
   - Local/LAN UDP peers and remote Cloudflare Tunnel peers can join the same server simultaneously.
3. **Permanent Custom Domain (Optional):**
   - Set `tunnel_token` and `tunnel_url` under `[network]` in `gottwoapples-server.ini` to use a Named Cloudflare Tunnel instead of an ephemeral Quick Tunnel.

---

## Configuration Basics

- **Main settings:** `<LarpCity folder>\bin\GotTwoApples\GotTwoApples.ini` (migrated automatically from `TidesTrainer.ini` / `menyooConfig.ini`).
- **Game addresses:** `<LarpCity folder>\bin\GotTwoApples\rvas.json` (copied from `config/rvas.json`). Missing or zero keys disable only the feature that uses them.
- **Hot reload:** press **`Ctrl + F7`** in-game to reload `GotTwoApples.ini` and `rvas.json` without restarting.
- **Quick disable:** set environment variable `MENYOO_DX12=0` to bypass the mod without removing `dxgi.dll`.

---

## Building from Source

```powershell
# Build the full workspace (dxgi.dll proxy, gottwoapples-server.exe, and libraries)
cargo +stable-x86_64-pc-windows-msvc build --release --workspace

# Run the full test suite (single-threaded because tests share global state)
cargo +stable-x86_64-pc-windows-msvc test --release --workspace -- --test-threads=1
```

Build outputs are placed in `target\release\dxgi.dll` and `target\release\gottwoapples-server.exe`. Copy `config\rvas.json` to `<LarpCity folder>\bin\GotTwoApples\rvas.json` alongside the built binaries, or run `scripts\make-share-zip.ps1` to package `GotTwoApples-<date>.zip`.

### Workspace Layout

| Path | Description |
|---|---|
| `src/` | Core trainer (`menyoo-dx12` crate): DX12 renderer, menu, game hooks, co-op client |
| `proxy/` | Drop-in `dxgi.dll` proxy loader |
| `server/` | Dedicated UDP co-op server (`gottwoapples-server`) |
| `crates/gottwoapples-coop-proto/` | Shared co-op wire protocol (`gottwoapples-coop-proto`) |
| `crates/menyoo-plugin-sdk/` | Native plugin SDK (`menyoo-plugin-sdk`) |
| `config/rvas.json` | Verified RVAs for game build `1.0.2.1` |
| `config/rvas.example.json` | Blank RVA template listing every recognized key |
| `docs/` | Install guide, known issues, co-op test checklist, and static research notes |

---

## Troubleshooting

Check `<LarpCity folder>\bin\GotTwoApples\GotTwoApples.log` first — every runtime line is prefixed with `[GotTwoApples]`:

- **No `GotTwoApples.log` created:** `dxgi.dll` was not loaded from `<LarpCity folder>\bin\`, or antivirus quarantined it.
- **Menu opens, features inactive:** confirm `bin\GotTwoApples\rvas.json` is up to date for game build `1.0.2.1` and matches your build.
- **Controller does not navigate the menu:** verify `$env:LARP_TRAINER = '1'` is still present in `<LarpCity folder>\bin\launch.ps1`.
- **Co-op issues:** check `[GotTwoApples] Co-op:` lines in `GotTwoApples.log` on **both** host and client PCs.
- **Game crash (`0x887A0005` / device removed):** inspect `<LarpCity folder>\logs\play.log.err`; GPU device-removed crashes are usually caused by the emulator/driver rather than GotTwoApples.

See [docs/KNOWN_ISSUES.md](docs/KNOWN_ISSUES.md) for more detail.

---

## Credits & Acknowledgements

- **[menyoo-dx12](https://github.com/joeplenty/menyoo-dx12)** by **joeplenty** — upstream DX12 overlay and trainer framework (MIT License; see [LICENSES/MIT-menyoo-dx12.txt](LICENSES/MIT-menyoo-dx12.txt)).
- **[VISE](https://github.com/letilav0/VISE)** by **letilav0** — natives catalogue research and ABI reference (MIT License; see [LICENSES/MIT-VISE.txt](LICENSES/MIT-VISE.txt)).
- **[cloudflared](https://github.com/cloudflare/cloudflared)** by **Cloudflare, Inc.** — bundled tunnel client for IP-private co-op hosting (Apache License 2.0; see [LICENSES/Apache-2.0-cloudflared.txt](LICENSES/Apache-2.0-cloudflared.txt)).
- **Contributors:** **TideOPL** and **Andy** (see [AUTHORS.md](AUTHORS.md)).

---

## Licence

GotTwoApples is free software: you can redistribute it and/or modify it under the terms of the **GNU General Public License v3.0 or later** (`GPL-3.0-or-later`).

See [LICENSE](LICENSE) for the full GPL-3.0 text and [NOTICE.md](NOTICE.md) / [LICENSES/](LICENSES/) for upstream third-party notices.

**Credit required:** under the additional terms in [LICENSE-ATTRIBUTION.md](LICENSE-ATTRIBUTION.md) (GPL-3.0 section 7(b)/(c)), anyone who shares this project, a fork of it, or a mod built on it must keep the credit *"Based on GotTwoApples by TideOPL and contributors: https://github.com/TideOPL/GotTwoApples"* in its readme and on any About/credits screen, and must mark modified versions as modified.

PORTWATCH VERIFICATION - 34920123
