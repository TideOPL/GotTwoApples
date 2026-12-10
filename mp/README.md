# GotTwoApples MP (`GotTwoApplesMP.dll`)

Standalone multiplayer mod DLL (**MP 1.0.0**, Gate 1 skeleton) for GTA VI Xbox Series `1.0.2.1` running under LarpCity (`larp.exe`).

Built as a plain Windows x64 `cdylib` (`GotTwoApplesMP.dll`, **not** `.asi`) so LarpCity's built-in `mods\` loader loads it **exactly once** on both v1.2.4 and v1.3.0 — standalone, beside our menu (`bin\dxgi.dll`), or beside `ViceHook.dll` + `Kerosene.asi`.

---

## Install

1. **Build `GotTwoApplesMP.dll`:**
   ```powershell
   cd menyoo-dx12-src
   cargo +stable-x86_64-pc-windows-msvc build --release --workspace
   ```
   Output DLL: `target\release\GotTwoApplesMP.dll`.

2. **Copy the DLL into LarpCity's `mods\` folder:**
   ```text
   <LarpRoot>\mods\GotTwoApplesMP.dll
   ```
   *(LarpCity also scans `<LarpRoot>\bin\mods\` and `%LOCALAPPDATA%\larp\mods\`, with `<LarpRoot>\mods\` taking top priority.)*

3. **`rvas.json` handling:**
   `GotTwoApplesMP.dll` searches for `rvas.json` in `gottwoapples-game`'s canonical order:
   1. `<dll dir>\GotTwoApplesMP\rvas.json` (e.g. `<LarpRoot>\mods\GotTwoApplesMP\rvas.json`)
   2. `<LarpRoot>\bin\GotTwoApples\rvas.json` *(automatically reused if our menu is installed!)*
   3. `config\rvas.json` (working directory fallback)

   If you are running **standalone** without our menu (`bin\dxgi.dll`), copy `config\rvas.json` to `<LarpRoot>\mods\GotTwoApplesMP\rvas.json` so `main_tick` and local player position reads attach.

4. **Controller hold in standalone mode (recommended):**
   To allow LarpCity's shared pad-hold page (`0x5A52_4F58_0000`) to prevent controller buttons (`D-pad`, `A`, `B`, `LB`, `RB`) from leaking into the game while the MP menu is open, ensure `<LarpRoot>\bin\launch.ps1` sets:
   ```powershell
   $env:LARP_TRAINER = '1'
   ```
   *(Keyboard navigation and typing suppression always work regardless of `LARP_TRAINER`.)*

5. **Runtime data folder:**
   On first load, the DLL creates `<dll dir>\GotTwoApplesMP\` containing:
   - `mp.ini` — player name, `menu_key` (default `0x7A` = `F11`), `pad_combo` (default `RB+DpadRight`), `show_hud`, `profile`, `last_server`, and `[server]` placeholders (`public`, `use_tunnel`).
   - `GotTwoApplesMP.log` — written off-thread via a bounded channel (flushed every 250 ms and on important lines).
   - `profile.log` — created when `Profiler` is enabled; writes 5-second `mp_total` and `mp_overlay` p50/p95/p99/max summaries (S5 §5.3 format).

---

## Controls (Gate 1)

| Action | Keyboard | Controller |
|---|---|---|
| Open / Close MP Menu | `F11` (configurable in `mp.ini`) | `RB + D-pad Right` (configurable in `mp.ini`) |
| Navigate | `Arrow Keys` / `Numpad 2/4/6/8` | `D-pad` |
| Select / Toggle / Edit | `Enter` / `Numpad 5` | `A` / `Cross` |
| Back / Cancel / Close | `Backspace` / `Esc` / `Numpad 0` | `B` / `Circle` |
| Paste Link or Address | `Ctrl+V` (in Join text field or while highlighted) | — |

---

## Gate 1 In-Game Verification Checklist

Run these live checks in GTA VI (`1.0.2.1`) under LarpCity before moving to networking (Gate 2):

### S1 T1 — LarpCity `mods\` Single-Load Check (v1.2.4 & v1.3.0)
- [ ] Place `GotTwoApplesMP.dll` in `<LarpRoot>\mods\` (also test alongside `ViceHook.dll` + `Kerosene.asi`).
- [ ] Check `<LarpRoot>\logs\play.log`: `INFO larp::mods: mod loaded mod_name=GotTwoApplesMP path=...\mods\GotTwoApplesMP.dll` appears **exactly once**, **before** `mapped at` / `swap chain`.
- [ ] Check `<LarpRoot>\mods\GotTwoApplesMP\GotTwoApplesMP.log`: clean startup banner, `mp.ini` created/loaded, `rvas.json` loaded, `title_image_base` resolved, and `MainTick` registered.

### S1 T2 — Standalone DXGI Present Host (NO `bin\dxgi.dll`)
- [ ] Remove/rename `<LarpRoot>\bin\dxgi.dll` and launch with only `<LarpRoot>\mods\GotTwoApplesMP.dll`.
- [ ] Confirm `GotTwoApplesMP.log` reports `StandaloneIatInstalled` (or `StandaloneLateFallbackInstalled`) and `About -> HookHub Owner` shows `GotTwoApplesMP (Standalone)` and `Our Menu: Not detected (standalone)`.
- [ ] Press `F11` (and `RB + D-pad Right`): plain MP menu opens, `MP 1.0.0` draws bottom-right, navigation & `Esc`/`B` close work without moving the character or popping the GTA pause menu.
- [ ] Toggle `Alt+Enter` / resize window: overlay resizes cleanly with zero crash or D3D12 device loss.
- [ ] Close MP menu (with `Preview HUD` off): confirm **0.00 ms** idle overhead (LarpCity `F9` perf panel shows identical FPS vs DLL removed).

### S1 T3 — Co-Loaded `bin\dxgi.dll` + `mods\GotTwoApplesMP.dll` via HookHub
- [ ] Launch with **both** `<LarpRoot>\bin\dxgi.dll` and `<LarpRoot>\mods\GotTwoApplesMP.dll` present.
- [ ] Confirm `About -> Our Menu` shows `Detected (bin\dxgi.dll)` and `About -> HookHub Owner` shows `bin\dxgi.dll (Our Menu)`.
- [ ] Confirm both DLLs share `title_image_base` immediately (no 55 s timeout in either log) and `About -> Player` updates `pos x, y, z` every second as you move.
- [ ] Open MP menu (`F11` / `RB + D-pad Right`) and Trainer menu (`F7` / `RB + D-pad Left`) independently: `0x5A52_4F58_000C` (`menu_open`) stays strictly `0` or `1`, and releasing `B` / `RB + D-pad Right` after closing does not trigger crouch/cover/radio.

### S1 T4 — Coexistence with `ViceHook.dll` + `Kerosene.asi`
- [ ] Launch with `mods\ViceHook.dll` + `mods\Kerosene.asi` + `mods\GotTwoApplesMP.dll` (both standalone and with `bin\dxgi.dll`).
- [ ] Confirm zero duplicate loads on LarpCity v1.2.4 and v1.3.0, zero crashes, ViceHook's D2D overlay and GotTwoApples MP's DX12 overlay both render cleanly in borderless mode, and Kerosene + MP ticks both stay stable.

### S2 T1 — Plain HUD Rendering, Cost, HDR/SDR & OBS Compatibility
- [ ] Open `Settings -> Preview HUD -> On`: confirm plain small text draws with legible 1 px drop-shadow and **zero background boxes/pills**:
  - Top-left: `— ms · 1/8 · Host: <player name>`
  - Bottom-right: `MP 1.0.0`
- [ ] Verify crisp text on SDR and HDR (`LARP_HDR=1`) and across 1080p / 1440p / 4K; verify visible in OBS Game Capture.
- [ ] Toggle `F9` (LarpCity performance panel): verify `F9` still opens Larp's panel cleanly and frametime delta with Preview HUD on is `< 0.1 ms` (within noise); when closed & Preview HUD off, delta is `0.00 ms` and Frame Gen remains undisturbed.

### Menu Shell, Input, Confirm Dialog & Profiler Checks
- [ ] `Server Browser` and `Host` open cleanly showing placeholder `Coming soon`.
- [ ] `Join by Link or Address`: paste a URL/address with `Ctrl+V` (and type with keyboard), press `Enter` or `Connect`; verify `last_server` is saved to `mp.ini` and persists across restarts without typing leaking into gameplay.
- [ ] `Settings -> Player Name`: edit name and verify Preview HUD top-left updates immediately and saves to `mp.ini`.
- [ ] `Settings -> Public`: with `Cloudflare Tunnel` Off, turning `Public` On shows the confirm dialog `"Your IP address will be visible to everyone in the server browser. Turn on Cloudflare Tunnel to hide it."`; Cancel keeps it Off, Confirm turns it On; when `Cloudflare Tunnel` is On, `Public` toggles directly without dialog.
- [ ] `Settings -> Profiler -> On`: wait 5+ seconds and check `<dll dir>\GotTwoApplesMP\profile.log` for S5 §5.3 entries containing `mp_total` and `mp_overlay` p50/p95/p99/max and `mem_syscalls 0`.

### Our Menu Regression Check
- [ ] **Our menu still works identically:** `F7` opens/closes GotTwoApples menu, controller (`RB + D-pad Left`, D-pad, `A`/`B`) works identically, all trainer features behave identically, and **old co-op connects and plays normally**.
