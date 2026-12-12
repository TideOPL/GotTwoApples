# GotTwoApples MP `v1.0.2`

An open-source multiplayer mod for the Xbox Series game build `1.0.2.1` running on PC under **LarpCity** or **VODKA**.

The mod (`GotTwoApplesMP.dll`) works on its own, beside any menu. Its parts:

- a dedicated UDP server (`gottwoapples-mp-server`), with optional Cloudflare Tunnel hosting that keeps the host's IP hidden;
- a small server-list service (`gottwoapples-master`) for the in-game Server Browser.

> **Disclaimer**
> - GotTwoApples MP is an **unofficial fan project**. It is **not** affiliated with, endorsed by, or associated with Rockstar Games or Take-Two Interactive.
> - This repository **contains no game files, game assets, or copyrighted game disassembly**.
> - You **must legitimately own the game**.
> - **Do not use it to harm, harass, or grief other players.**

---

## What syncs

- **Players and vehicles:** players on foot and in any vehicle (cars, bikes, boats, planes, helicopters), jumps and climbs, and 1:1 on-foot animation (pose sync).
- **Outfits and car looks:** outfits, plus vehicle looks (liveries, extras, mods).
- **Car controls:** lights, siren, horn, engine, doors and indicators.
- **World:** the radio station, the host's time of day and weather, and passengers.
- **Missions:** mission blips are hidden and mission starts blocked while in a session. Empty World (on by default) removes traffic so everyone sees the same streets.

## Install

With the game closed:

1. Copy `GotTwoApplesMP.dll` into the launcher's `mods\` folder (LarpCity: next to `bin\`; VODKA: next to `vodka.exe`).
2. Copy `config/rvas.json` to `mods\GotTwoApplesMP\rvas.json`.
3. Copy `cloudflared.exe` into `mods\GotTwoApplesMP\` if you want to host through Cloudflare Tunnel.

## Controls

| Action | Keyboard | Controller |
|---|---|---|
| MP menu (Server Browser, Host, Join, Settings, Chat) | `F11` | `RB + D-pad Right` |
| Chat | `]` | — |

Both keys can be changed in **Settings**. Your settings live in `mods\GotTwoApplesMP\mp.ini`.

## Hosting

- **In game:** **Host** in the MP menu. With Cloudflare Tunnel on (the default), you get a `https://….trycloudflare.com` link to send your friends.
- **24/7 dedicated server (Docker):** see [mp-server/deploy/README.md](mp-server/deploy/README.md).
- **Server list service:** see `master/deploy/`.

## Building from source

Requires the Rust MSVC toolchain on Windows. The server and the master service also build on Linux.

```powershell
# MP mod (target\release\GotTwoApplesMP.dll) and server
cargo +stable-x86_64-pc-windows-msvc build --release -p gottwoapples-mp -p gottwoapples-mp-server

# Full test suite (single-threaded because tests share global state)
cargo +stable-x86_64-pc-windows-msvc test --release --workspace -- --test-threads=1
```

### Workspace layout

| Path | Contents |
|---|---|
| `mp/` | The MP mod (`GotTwoApplesMP.dll`): net thread, sync, HUD, MP menu |
| `mp-server/` | Dedicated server, tunnel/WebSocket bridge, Docker deploy, load generator (`examples/loadtest.rs`) |
| `master/` | Server-list service |
| `crates/gottwoapples-mp-proto` | Wire protocol v3 |
| `crates/gottwoapples-game` | Game memory access, entities, vehicles, peds, pose |
| `crates/gottwoapples-hookhub` | Shared main-tick, Present and skinning hooks |
| `crates/gottwoapples-mp-ui` | MP menu and HUD drawing |
| `config/rvas.json` | Game addresses for build `1.0.2.1` |
| `docs/research/mp2/` | Design notes and research (animation sync, load test, …) |

## Troubleshooting

Check `mods\GotTwoApplesMP\GotTwoApplesMP.log` first, on **both** players' PCs. `profile.log` in the same folder shows the mod's cost per frame.

---

## Credits & Acknowledgements

- **[menyoo-dx12](https://github.com/joeplenty/menyoo-dx12)** by **joeplenty**: upstream framework parts of the game layer came from (MIT License; see [LICENSES/MIT-menyoo-dx12.txt](LICENSES/MIT-menyoo-dx12.txt)).
- **[VISE](https://github.com/letilav0/VISE)** by **letilav0**: natives catalogue research (MIT License; see [LICENSES/MIT-VISE.txt](LICENSES/MIT-VISE.txt)).
- **[cloudflared](https://github.com/cloudflare/cloudflared)** by **Cloudflare, Inc.**: tunnel client for IP-private hosting (Apache License 2.0; see [LICENSES/Apache-2.0-cloudflared.txt](LICENSES/Apache-2.0-cloudflared.txt)).
- **Contributors:** **TideOPL** and **Andy** (see [AUTHORS.md](AUTHORS.md)).

---

## Licence

GotTwoApples MP is free software: you can redistribute it and/or modify it under the terms of the **GNU General Public License v3.0 or later** (`GPL-3.0-or-later`).

See [LICENSE](LICENSE) for the full GPL-3.0 text and [NOTICE.md](NOTICE.md) / [LICENSES/](LICENSES/) for upstream third-party notices.

**Credit required:** the additional terms in [LICENSE-ATTRIBUTION.md](LICENSE-ATTRIBUTION.md) (GPL-3.0 section 7(b)/(c)) apply to anyone who shares this project, a fork of it, or a mod built on it. They must:

- keep the credit *"Based on GotTwoApples by TideOPL and contributors: https://github.com/TideOPL/GotTwoApples"* in their readme and on any About/credits screen;
- mark modified versions as modified.
