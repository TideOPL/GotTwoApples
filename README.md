# Tide's Trainer

A trainer and co-op mod for GTA VI on PC, run through larp (LarpCity). It loads as a `dxgi.dll` next to `larp.exe`
and draws its menu over the game.

Tide's Trainer is a fork of [menyoo-dx12](https://github.com/joeplenty/menyoo-dx12) by joeplenty, cut down to the
features that work and with its own co-op server.

## Install

1. Get `TidesTrainer-<date>.zip` and unzip it.
2. Double-click **Install Tide's Trainer**. It finds your LarpCity folder (or asks for it) and backs up anything it
   replaces to `bin\TidesTrainer-backup`.
3. Start the game as usual and press **F7** (or hold **RB** and press **D-pad Left**).

To remove it, double-click **Uninstall Tide's Trainer**. Settings are in `<LarpCity>\bin\TidesTrainer\TidesTrainer.ini`
and the log is `TidesTrainer\TidesTrainer.log`.

## What's in it

- **Player:** god mode, wanted level, stamina, player model and animals, Wardrobe (by category, with the camera on
  your character) and body.
- **Vehicles:** spawner, customs, a preview of the car before you spawn it, spawned cars without trackers and with
  their keys.
- **Teleport, Weapons, Inventory & cash, Weather, Time.**
- **World, Object Spooner, Fun & Chaos.**
- **FreeCam:** left stick / WASD to fly, right stick / mouse to look, RT / E up, LT / Q down, L3 / Shift fast,
  R3 / Ctrl slow, Z / C roll.
- **Testing:** features that haven't been checked in game yet, including Online co-op. Things move out of Testing
  once they're confirmed to work.

## Co-op

Testing > Online (P2P Co-Op). One player runs the server, everyone else joins it.

- **Host:** Start Server On This PC, or run `TidesTrainer\tides-server.exe` on its own (type `help` in its window for
  commands). Players outside your network need UDP port 7788 forwarded to the host.
- **Join:** Join Server... and type the host's address, as `203.0.113.5:7788`. Set Your Name first.
- **Riding along:** stand next to a friend's car and press F (Y on a pad) to get in the passenger seat.

What syncs today: time and weather, player positions, cars and the weapon in hand. Clothing, car colours and
animations are being worked on. **Everyone, the server included, must run the same build**: an older build drops
the newer data without saying so.

## Controls

| | Keyboard | Pad |
|---|---|---|
| Open / close | F7 (change in Settings) | RB + D-pad Left (R1 + Left on PlayStation) |
| Move | Arrow keys | D-pad |
| Select / back | Enter / Backspace | A / B |
| Page up / down | Page Up / Page Down | LB / RB |
| Reload data files | Ctrl + F7 | |

## Building

Needs Rust with the MSVC toolchain (the GNU one fails to link).

```powershell
cargo +stable-x86_64-pc-windows-msvc build --release
cargo +stable-x86_64-pc-windows-msvc test --release -- --test-threads=1
```

This builds `target\release\dxgi.dll` (the trainer) and `target\release\tides-server.exe`. The tests share global
state, so run them on one thread. `scripts\make-share-zip.ps1` makes the install zip.

| Folder | What it is |
|---|---|
| `src/` | The trainer: menu (`menu.rs`), game calls (`hook.rs`, `trainer.rs`), co-op client (`coop.rs`) |
| `proxy/` | The `dxgi.dll` proxy that loads it |
| `server/` | `tides-server`, the dedicated co-op server |
| `crates/tides-coop-proto/` | The co-op packet format shared by the trainer and the server |
| `config/rvas.json` | The real game addresses for GTA VI 1.0.2.1: copy it to `LarpCityin\TidesTrainervas.json` after every build (the trainer needs it; missing keys switch features off) |
| `config/rvas.example.json` | Blank template with every key at 0 (the list of keys the trainer knows) |

## Licence

MIT (see `LICENSE`). Based on menyoo-dx12, copyright (c) 2026 joeplenty.
