# Subtle Top-Left Co-Op Server Info HUD — Research & Design Notes

## 1. Goal

Show a low-key, FiveM-style server details badge in the top-left corner while connected to a GotTwoApples co-op server (`gottwoapples-server` dedicated or in-game host), without fighting GTA's native HUD or GotTwoApples's menu.

---

## 2. How Multiplayer Mods Do Unobtrusive Server Info

### FiveM / RedM (Cfx.re)
- **Built-in client overlays**:
  - `cl_drawfps` / `cl_drawperf` / Canary update-channel watermark: small sans-serif corner text (`~11–13px` at 1080p), low-opacity or subtle shadow/outline so it stays legible over bright sky without a heavy box.
- **Popular NUI watermark resources** (*Simple Watermark*, *BR0KK3R/watermark-script*, QBCore/ESX/ox_lib HUD badges):
  - **Position**: Top-left (`top: 16–25px`, `left: 16–25px` at 1080p) or top-right above custom status icons. Top-left is preferred on GTA because GTA's native Wanted Stars / Cash / Ammo stack occupies top-right (`y ≈ 24..156`) and Radar / Minimap + `THEFEED` notifications occupy bottom-left.
  - **Size**: Single compact row (~24–28px tall), `12–13px` font size, subtle horizontal padding (`8–12px`), tight `gap` (`6–8px`), rounded corners (`4–6px`).
  - **Opacity & styling**: Low-opacity dark glass pill (`rgba(10–15, 10–15, 15–20, 0.35–0.55)`), faint `1px` light rim (`rgba(255, 255, 255, 0.08–0.12)`), muted white/off-white text (`0.70–0.90` alpha) with server name slightly stronger than metadata, thin muted dividers (`|` or `·` at `0.20–0.30` alpha).
  - **Font**: Clean modern sans-serif (Inter / Poppins / Segoe UI / GTA's Chalet London — never heavy display fonts like Pricedown).
  - **Fields shown**: Server name, local server ID (`#N` / `ID: N`), players online (`n/max`), ping (`NNms`). Some RP HUDs also include in-game time or voice icon; we omit time since GotTwoApples already has a dedicated top-right Clock HUD toggle.
  - **Update cadence**: Polled at `0.5–1.0s` (never per-frame) to avoid UI/NUI churn.
  - **When hidden**: Hidden automatically on Pause Menu (`IsPauseMenuActive()`), scripted cutscenes (`IsCutscenePlaying()` / `IsCinematicCamRendering()`), screen fades (`IsScreenFadedOut()`), and photo/screenshot modes.

### RageMP & alt:V
- Follow the same pattern via CEF overlays toggled on `isPauseMenuActive()` / `isCutscenePlaying()` at `200–300ms` intervals.
- Minimalist RP servers commonly place a single-line semi-transparent pill in the top-left with a small colored connection dot (green healthy, amber high latency, red disconnected/stalled), server name, player count, `#ID`, and ping in `ms`.

---

## 3. GotTwoApples Screen Budget & Collision Constraints (1920×1080 Logical Canvas)

All overlay widgets draw in logical `1920×1080` coordinates and scale 1:1 to native swapchain backbuffers (`720p`, `1080p`, `1440p`, `4K`, `3440×1440`) via `Canvas` + `TextRasterizer` (HiDPI scaling from PR #7).

| Screen Region | Occupant | Logical Bounds (`1920×1080`) |
|---|---|---|
| Top-Right | GTA Wanted Stars / Cash / Ammo | `y = 24..156` |
| Top-Right (below) | Trainer FPS, Telemetry, XYZH, Clock, Profiler | `right = 1888`, `y >= 168` |
| Top-Center | Trainer Compass Strip / Spooner HUD | `x = 790..1130, y = 20..54` (Spooner `x = 700..1220, y = 20..126`) |
| Bottom-Left | GTA Minimap + `THEFEED` Toasts | `x = 34..382`, `y = 700..1050` |
| Bottom-Right | Speedometer + Instructional Buttons | `x = 1668..1884`, `y = 922..1060` |
| Left (when menu open) | Trainer Menu Panel (default `menu_pos = 0,0`) | `x = 115..499`, `y = 82..780` (shop banner `y = 60..`, Modern UI `y = 88..` + shadow to `~72`) |
| Top-Left (free-roam) | **Vacant** (occasional GTA help text sits around `y ≈ 44..140`) | **Target: `x = 18, y = 14, h = 26, max_w = 480`** |

Key takeaways:
- Tucking the pill at `(18, 14)` with height `26px` (`y = 14..40`) keeps it **above** both GTA's top-left help prompt and the default trainer menu (`y >= 60..88`), and `~290px` clear of the top-center compass (`x = 790`).
- If the user moves the trainer menu via `menu_pos_x` / `menu_pos_y` so its bounding box overlaps our pill (with a `6px` clearance margin), we hide the server HUD automatically while the menu is open.

---

## 4. Chosen Design

### Visual Appearance
- **Geometry**: Logical `x = 18`, `y = 14`, height `26px`, corner radius `5.0px`, horizontal padding `10px`, max total width `480px`.
- **Surface**: Translucent dark slate `Rgba(10, 13, 19, 128)` (~50% alpha) with a faint `1px` border `Rgba(255, 255, 255, 24)` (~9% alpha). No drop shadow, no loud accent bar.
- **Status dot**: `3.0px` radius circle at `x + 11`, vertically centered:
  - Healthy connected (`joined && host_silent_secs < 3`): muted green `(78, 214, 142, 210)`; amber `(238, 186, 82, 210)` when `ping_ms >= 120`; soft coral `(235, 102, 102, 210)` when `ping_ms >= 220`.
  - Joining (`!joined`): amber `(238, 186, 82, 200)`.
  - Silent / stalled (`host_silent_secs >= 3`): soft coral `(235, 102, 102, 215)`.
- **Typography**: `MenuFont::Arial` (Chalet London / Segoe UI), `13px` logical height:
  - Server name: `bold = true`, `Rgba(238, 243, 250, 212)` with subtle `1px` dark outline `Rgba(0, 0, 0, 115)` for sky readability. Truncated cleanly to max `22` characters (`...`) so long server names never crowd the screen.
  - Metadata segments: `bold = false`, `Rgba(196, 206, 222, 186)` with subtle `1px` outline `Rgba(0, 0, 0, 95)`, separated by ` · `.

### Fields Shown (from `crate::coop::status()`)
1. **Server name**: `st.server_name` (falls back to `st.remote_addr`, or `"Hosting"` in `COOP_MODE_HOST` before the name arrives).
2. **Your player ID**: `#<player_id>` when `st.player_id > 0`.
3. **Player count**: `<server_players>/<server_max_players>` when `server_max_players > 0` (falls back to `<n> online` if `max == 0` and `players > 0`).
4. **Connection / Ping**:
   - If `!st.joined`: `"Joining..."` (replaces player/ping metadata until handshake completes).
   - Else if `st.host_silent_secs >= 3`: `"No reply <N>s"`.
   - Else if `Some(ms) = st.ping_ms`: `"<ms>ms"`.
5. **Traffic role** (only when `st.share_traffic` is enabled and actively grouped):
   - `RoleKind::Owner` -> `"Owner"`
   - `RoleKind::Follower` -> `"Follow #<traffic_owner>"` (or `"Following"` if owner is `0`)
   - `RoleKind::Solo` -> omitted to keep the pill minimal when roaming alone.

### ASCII Mockup
```text
Connected (normal):
  ╭────────────────────────────────────────────╮
  │ ● Vice City Co-Op · #2 · 4/16 · 28ms       │
  ╰────────────────────────────────────────────╯

Connected (sharing traffic as follower of #1):
  ╭───────────────────────────────────────────────────────╮
  │ ● Vice City Co-Op · #2 · 4/16 · 34ms · Follow #1      │
  ╰───────────────────────────────────────────────────────╯

Joining:
  ╭────────────────────────────────────╮
  │ ● 203.0.113.5:7788 · Joining...    │
  ╰────────────────────────────────────╯
```

### Auto-Hide Rules
The HUD is only drawn while connected/joining (`coop::is_active()` && `mode != COOP_MODE_OFF`) and toggled ON (`Server Info HUD`, default ON):
- **Menu overlap**: Automatically hidden when `state.is_open` AND the trainer menu panel's bounding rect (Classic, Classic+ShopBanner, or Modern+Shadow) intersects the pill's bounding rect (with `6px` margin).
- **Pause / Loading (cheap read-only RVA checks, polled at ~400ms)**:
  - Hidden when `g_is_game_paused != 0` (Pause Menu / Progress UIApp / loading pauses).
  - Hidden when `local_player_ped == 0` (loading screens / title / world transitions when live `title_image_base != 0` and `rvas.loaded`).
- **Photo Mode & Cinematic Bars (lock-free)**:
  - Hidden when `hook::photo_booth_running()`, `hook::photo_mode_cam_active()`, or `state.cfg.cinematic_bars` is active.
- *Note on hard cutscenes*: `rvas.json` does not currently expose a `g_cutscene_playing` global, so scripted gameplay cutscenes are not detected separately yet; once such an RVA is added, it slots directly into the existing `coop_hud_game_hidden` check.

### Performance Strategy
- **When co-op is off**: single `bool` + relaxed `AtomicBool` load (`coop::is_active()`), `0` locks, `0` allocations.
- **When co-op is active**: `coop::status()` is polled at most once every `400ms` inside `MenyooRenderer`, formatting into reusable `String` buffers (`clear()` + `fmt::Write`) so steady-state frames do **zero heap allocations** and hit `TextRasterizer`'s LRU measure/glyph caches with zero GDI syscalls.

### Setting & Config Persistence
- Menu location: **Testing > Online (P2P Co-Op) > Server Info HUD** (toggle, default ON).
- Proposed `GotTwoApples.ini` key (for `src/config.rs` under `[coop]`): `server_hud = true` (field `pub coop_server_hud: bool`).
