# MP Spike S2: Plain Small HUD Text, Minimal MP Menu, and Input Handling

> **Scope & Provenance:** Research-only architecture spike for **GotTwoApples MP** (separate multiplayer DLL targeting GTA VI Xbox Series `1.0.2.1` running under LarpCity `larp.exe`).
>
> **Primary sources verified directly:**
> - **Game binary:** `game_scarlett_master.exe` (Xbox Series `1.0.2.1`, PE64 `ImageBase = 0x140000000`, `SizeOfImage = 0x0B06D000`, `TimeDateStamp = 0x6AF783D4`) disassembled directly via `pefile` + `capstone 5.0.7`.
> - **LarpCity binary & docs:** `larp-gwh/bin/larp.exe` (LarpCity v1.2.4, commit `00af3db5`, SHA-256 `81C91BD9...`), `larp-gwh/README.txt`, `larp-gwh/options.ini`, `larp-gwh/controls.example.ini`, `larp-gwh/bin/launch.ps1`.
> - **GotTwoApples repo (`menyoo-dx12-src`):** `src/render.rs`, `src/gpu.rs`, `src/d3d12_quad.rs`, `src/hook.rs`, `src/trainer.rs`, `src/larp_hold.rs`, `src/lib.rs`, `src/config.rs`, `proxy/src/lib.rs`, `config/rvas.json`, `docs/research/vise/NOTES.md`, `docs/research/hud/NOTES.md`.
> - **VISE (`letilav0/VISE`):** `profiles/natives.1.0.2.1.json` (6,829 verified natives, local copy `natives.json`), `docs/ui/README.md`, `docs/ui/c-abi.md`, `docs/ui/hud.md`, `docs/ui/prompts.md`, `docs/ui/pause-settings.md`, `docs/re-shards/hud-ui-camera-1.0.2.1.md`, `core/src/game_ui.cpp`, `core/src/hud_hint.cpp`, `core/src/objective_text.cpp`, `plugins/vise-menu/src/menu_settings.hpp`.
> - **ViceHook (`0x000NULL/vicehook`):** `src/overlay.cpp`, `src/input.cpp`, `menu/menu.cpp`.

---

## Executive Verdict

1. **Game's own text drawing (Q1): NO immediate-mode text or rect natives exist in GTA VI `1.0.2.1`.** GTA V's `BEGIN_TEXT_COMMAND_DISPLAY_TEXT` / `ADD_TEXT_COMPONENT_SUBSTRING_*` / `END_TEXT_COMMAND_DISPLAY_TEXT` / `SET_TEXT_SCALE` / `SET_TEXT_FONT` / `GRAPHICS::DRAW_RECT` and RDR2's `UIDEBUG::_BG_DISPLAY_TEXT` were **completely removed** from the 6,829 script natives in `1.0.2.1`. The only 2D drawing native left is UV-textured sprite submission (`GRAPHICS::_DRAW_SPRITE_WITH_UV` `0x03C07D40` → `scrThread`-free `0x03C34710`), which is hard-capped at **400 quads total per frame** (`cmp rdx, 0x18F` at `0x029E31F6`) — too small for a server browser + menu and dependent on untested `TxdStore` texture-creation internals.
2. **VISE Game-UI (Q2): Do NOT depend on VISE's loader or port its GameUI detours.** VISE's `vise_gameui_api_v1` C ABI requires VISE's core DLL and script-tick thread, and its own docs mark all surfaces *"built and byte-checked, not run in game"*. The **one** game-native text surface worth optionally using without VISE is the 2-RVA `scrThread`-free Type-11 feed toast already in `config/rvas.json` (`0x01390610` + `0x05A7A070`) for transient join/leave notices — **not** for persistent corner HUD or the MP menu.
3. **Minimal overlay design (Q3 — Recommended primary path):** Replace the trainer's 14.7–33.2 MB CPU canvas + GDI-per-string + fullscreen quad with a **tiny 32 KiB `R8_UNORM` glyph atlas** (uploaded **once** at init, with a `2×2` solid-white texel for flat menu rects) + a **64 KiB persistently mapped instance ring** + **one `DrawInstanced(4, N, 0, 0)` call** via HookHub's shared `Present` hook (Spike S1). Rebuilt **only** when text/menu changes; touches ~0.14% of screen pixels while HUD-only (**~0.015–0.04 ms/frame GPU**, **0.000 ms** when disconnected & closed).
4. **Menu key & input (Q4 — Critical collision caught!):**
   - **`F9` is NOT FREE in LarpCity v1.2.4!** Binary inspection of `larp.exe` and `larp-gwh/README.txt:64` proves LarpCity binds **`F9` = Performance panel** (and `F5` = mouse on-foot toggle, `F7` = first-person view, `F8` = vehicle camera auto-center, `F10` = settings menu).
   - **Recommended MP toggle:** **`F11` (`0x7A`, configurable in `mp.ini`; `F3` `0x72` as alternate)** + **`RB + D-Pad Right` (`0x0800 | 0x0200`)** (symmetric with Trainer's `RB + D-Pad Left`, already covered by LarpCity's `LARP_HELD_BUTTONS = 0x0FCC`, with a noted caveat only if ViceHook's `ViceMenu.asi` is also loaded).
   - **Critical LarpCity shared-page bug prevented:** Disassembly of `larp.exe` (`0x006FCFD9`) proves Larp checks **`menu_open == 1` (strict equality, not `!= 0`)**. Trainer and MP must coordinate through a single HookHub owner (or mutual exclusion) rather than writing independent bits or refcounts into `0x5A52_4F58_000C`.

---

## 1. The Game's Own Text Drawing

### 1.1 Absence of Immediate-Mode Text & Rect Natives in `1.0.2.1`

Scanning all **6,829** disassembly-verified natives across all **58** namespaces in `natives.json` (`build: 1.0.2.1`, verified 6,829/6,829 against `game_scarlett_master.exe`, `docs/research/vise/NOTES.md:45-47`):

- **0 matches** for `BEGIN_TEXT_COMMAND_DISPLAY_TEXT`, `END_TEXT_COMMAND_DISPLAY_TEXT`, `ADD_TEXT_COMPONENT_SUBSTRING_*`, `SET_TEXT_SCALE`, `SET_TEXT_FONT`, `SET_TEXT_COLOUR`, `SET_TEXT_CENTRE`, `SET_TEXT_WRAP`, `SET_TEXT_DROPSHADOW`, `SET_TEXT_OUTLINE`.
- **0 matches** for RDR2's `UIDEBUG` namespace (`_BG_DISPLAY_TEXT`, `_BG_SET_TEXT_SCALE`, `_BG_SET_TEXT_COLOR`).
- **0 matches** for `GRAPHICS::DRAW_RECT`, `DRAW_LINE`, `DRAW_BOX`, `DRAW_POLY`, or any Scaleform `BEGIN_SCALEFORM_MOVIE_*` native.
- **`.rdata` string scan of `game_scarlett_master.exe`:** `grcFont`, `CDebugDraw`, `CScriptHud`, `CSprite2d`, `DrawRect`, `DisplayText`, `UIDebug`, `TextDraw`, `FontRenderer` all return **0 hits**. `Scaleform::Render` (`ScaleformStore`, `Scaleform::Render::HAL::PopMask`, `Scaleform::Render::DrawableImage`) remains linked internally for the game's data-bound UIApps, but zero script-facing Scaleform or 2D text natives are exposed.

Both external modding frameworks independently reached the exact same conclusion:
- **VISE (`docs/re-shards/hud-ui-camera-1.0.2.1.md:16`):** *"GTA VI `1.0.2.1` removes all GTA V script-facing Scaleform, `DRAW_RECT`, and `BEGIN_TEXT_COMMAND_DISPLAY_TEXT` natives."* ([GitHub](https://github.com/letilav0/VISE/blob/main/docs/re-shards/hud-ui-camera-1.0.2.1.md))
- **ViceHook (`src/overlay.cpp:4`):** *"GTA VI's scripts have no drawing natives (its UI is data-bound), so ViceHook draws on its own."* ([GitHub](https://github.com/0x000NULL/vicehook/blob/main/src/overlay.cpp))

### 1.2 Verified Native Equivalents & Handler Evidence in `game_scarlett_master.exe`

Every handler below was disassembled directly from `game_scarlett_master.exe` (`ImageBase = 0x140000000`). All standard handlers wrap their inner implementation in `native_lock` (`0x00004B40` on lock global `0x0AAD44E0`) and tail-jump `native_unlock` (`0x04D9DAB0`).

| Subsystem / Native | 64-bit Hash | Handler RVA | Verified `E8`/`E9` Call Chain (`game_scarlett_master.exe`) | `scrThread` TLS (`0x00A54D90` / `gs:[0x58]`)? | Usable for Plain Corner HUD / MP Menu? |
|---|---|---|---|---|---|
| **`GRAPHICS::_DRAW_SPRITE_WITH_UV`** | `0x8D4DB9B0A2CE7065` | `0x03C07D40` | `0x03C07E05: E8` → `0x03C345D0` (`0x03C34618: E8` → `0x044FB010` TXD lookup; `0x03C346DE: E8` → **`0x03C34710`** shared push) | **NO** (100% TLS-free) | **Only as experimental textured-quad hack** (see §1.3; 400-quad hard cap, needs `grcTexture*` creation) |
| **`GRAPHICS::_DRAW_SCRIPT_SPRITE_WITH_UV`** | `0x9F47B86CD5A28148` | `0x03C07B10` | `0x03C07BD4: E8` → `0x03C34A60` (`0x03C34A8A: E8` → `0x03C2B660` 64-bit TXD hash lookup; `0x03C34B50: E8` → **`0x03C34710`**) | **NO** (100% TLS-free) | Same shared sprite queue `0x03C34710` |
| **`GRAPHICS::DRAW_SPRITE_ARX_WITH_UV`** | `0x7EA9CE4910A25596` | `0x03C07C20` | `0x03C07CEC: E8` → `0x03C34910` (aspect-adjusts width via `0x0A9450E0`/`0x0A9450E8`; `0x03C34A1C: E8` → `0x03C345D0` → **`0x03C34710`**) | **NO** (100% TLS-free) | Same shared sprite queue `0x03C34710` |
| **`GRAPHICS::SET_SCRIPT_GFX_DRAW_ORDER`** | `0xE374C7EB303387C6` | `0x03C15F20` | `0x03C15F43: E8` → `0x03C23EE0` (clamps `order <= 11`, writes `0x06C24490`) | **NO** | Helper for `0x03C34710` draw layer |
| **`HUD::SET_TEXT_RENDER_ID`** | `0xD72A98A81AAF321E` | `0x044C3F40` | `0x044C3F63: E8` → `0x044ED660` (writes `0x09E24988`, `0x044ED666: E9` → `0x0260C950`) | **NO** | Only sets render-target ID read by `0x029E2E70`; draws no text itself |
| **`GRAPHICS::GET_ACTUAL_SCREEN_RESOLUTION`** | `0xB7AE79EB148BBA50` | `0x03C08A60` | `0x03C08A88: E8` → `0x05EFBD20` (reads `u32` globals `0x092D7924`, `0x092D7928`) | **NO** | Utility only |
| **`HUD::_PLAY_HUD_MESSAGE_11`** (toast) & direct engine wrapper | `0xBA7724030088670D` | `0x044C1C70` / direct `0x05A79F60` | Handler: `0x044C1CEC: E8` → `0x05A50840` → `0x01CF06D0` → `0x01390610` + `0x01CA1CD0`. Direct: **`0x05A79F60`** (`rvas.json:536` `ui_game_feed_post`) → `0x05A79F8F: E9` → **`0x05A7A070`** → `0x05A7A130` (Type-11 ctor) + `0x00C1B970` (`hud.set_string`) + `0x05A7A170` → `0x01CA1CD0` (`hud.post`) | **NO** (direct `0x01390610` + `0x05A7A070` is 100% TLS-free) | **Transient toasts only** (join/leave notices). Animated card, fixed position, expires, re-post plays sound/anim — unsuitable for persistent corner HUD or menu |
| **`HUD::_PLAY_HUD_MESSAGE_07`** (hint/choice) | `0x5E66DD02E54CC35C` | `0x044C1AF0` | `0x044C1B6C: E8` → `0x044F24B0` → `0x044F2520` (`0x01390610` mgr, `0x04F97130` alloc `0xF8`, `0x023C0400` ctor, `0x01CA1CD0` post) | **NO** (queue path is TLS-free) | **NO:** occupies GTA's top-left tutorial box, collides with gameplay tips, animated card, choice rows do not draw (`VISE docs/ui/README.md:43`) |
| **`HUD::_STOP_ALL_HUD_MESSAGES_OF_TYPE`** | `0xD462AAF772414BFB` | `0x044BD000` | `0x044BD023: E8` → `0x044F7B90` (`0x044F7B97: E8` → `0x01390610`, `0x044F7BA6: E9` → `0x0225D2C0`) | **NO** | Utility to cancel messages |
| **`UILOG::UILOG_SET_CACHED_OBJECTIVE` / `_PRINT_` / `_CLEAR_`** | `0xBB8C275AF34A2E1E` / `0x2138E9FF1666FAAD` / `0xD884BE07200F2BE8` | `0x044CD4F0` / `0x044CCCA0` / `0x044BC7A0` | `0x044CF500` → `0x05809FC0` + `0x01504870`; `0x044D10B0` → `0x01503450`; `0x05809FA0` → `0x01A309E0` | **NO** (manager getter `0x05809FC0`) | **NO:** single bottom-center mission subtitle slot; cannot draw top-left/bottom-right or a menu |
| **`HUD::_UI_PROMPT_REGISTER_BEGIN` / `UI_PROMPT_SET_TEXT`** | `0xA5AE6BE6FB06821B` / `0x62CFE87AB90C8339` | `0x044FBAD0` / `0x0450BFB0` | `0x044FBAEE: E8` → `0x0451D0A0` (**`0x0451D0E4: E8` → `0x00A54D90`**); `0x0450BFD6: E8` → `0x0450C210` → `0x029E8D30` + `0x00508EC0` | **YES** (`0x00A54D90` `GetCurrentGtaScriptHandler`) | **NO:** requires active `scrThread`, dies when script exits, bottom-right button prompts only |
| **`HUD::_OPEN_LIST_MENU_AT_COORDS` / `_INSERT_LIST_MENU_ITEM` / `_CLOSE_LIST_MENU`** | `0x99E3B31A96BBCDB7` / `0x3D12B03B73A11760` / `0x147BAA06E0592E15` | `0x044C1310` / `0x044BFD00` / `0x044BD8F0` | `0x044F2E80` / `0x044F4860` / `0x044F71F0` → all call `0x04EC8B40` → `0x04EC8B60` + `0x004C2BA0` (`0x074F8AE8`) → `0x0225E270`/`0x0225E620`/`0x0225E430` | **YES** (`0x04EC8B6A` reads `gs:[0x58]` TLS) | **NO:** in-world 3D interaction list expecting GC `LocalizedText` handles, not a top-left HUD or server browser / IP-entry menu |
| **`HUD::_ACQUIRE_MISSION_HUD` / `_SET_MISSION_HUD_ITEM_TEXT_STRING`** | `0x97EEEEFD6783B02A` / `0x42E150EA5A2EFDD7` | `0x044BBCB0` / `0x044CD910` | `0x044F9740` (reads `0x09E24DE0`, `jmp 0x022DE4A0`); `0x044CF360` (`0x02055010` + `0x04FB5BF0` + `0x022DE920`) | **NO** (singleton `0x09E24DE0`) | **NO:** fixed mission-objective UIApp layout; cannot render arbitrary positioned plain text or interactive menu |
| **`HUD::_SHOW_DIALOG_WITH_OPTIONS`** | `0x8D57FCA15522B1C4` | `0x044CE2F0` | `0x044CE31E: E8` → `0x044CEE80` (packs up to 5 button hashes + background hash) | Check deeper (`0x044CEF5A+`) | **NO:** full-screen blocking modal alert dialog only |

### 1.3 Deep Dive: Could `DrawSprite_shared_inner` (`0x03C34710`) Draw a Glyph Atlas Without a `Present` Hook?

Disassembly of `0x03C34710` (called by all three `GRAPHICS::*DRAW_*SPRITE_WITH_UV` natives) reveals an interesting `scrThread`-free 2D sprite queue inside the engine:

```asm
; 0x03C3474C..0x03C347B5 (game_scarlett_master.exe)
lea   rcx, [rip + 0x5692f9d]   ; g_ScriptGfxQueue @ RVA 0x092C76F0 (double buffer)
movsxd rax, dword ptr [rip + 0x65dc5a5] ; g_ScriptGfxWriteIdx @ RVA 0x0A210D10
imul  rax, rax, 0x7d08         ; stride = 0x7D08 bytes per frame buffer
add   rcx, rax
call  0x029e31f0               ; ScriptGfx_alloc_slot(buf) -> slot* (0x50 bytes each)

; 0x029E31F0..0x029E3212 (ScriptGfx_alloc_slot)
mov   edx, dword ptr [rcx + 0x7d00] ; current count
cmp   rdx, 0x18f                    ; HARD CAP = 400 slots (0..399; 400 * 0x50 = 0x7D00)
ja    0x029e3213                    ; returns NULL when full!
```

`0x03C34710` takes a raw `grcTexture*` in `rcx`, screen-space `(cx, cy, w, h, rot)`, RGBA bytes (packed as `A<<24 | R<<16 | G<<8 | B` at `slot+0x2C`), and UV rect `(u1, v1, u2, v2)` at `slot+0x40..+0x4F`, transforms coordinates via `0x029E2E70` (using `g_text_render_id` `0x09E24988` and `g_script_gfx_draw_order` `0x06C24490`), and stamps `slot+0x38 = (al & 0xE0) | 4` — with **zero `scrThread` TLS**.

**Why this is NOT recommended as the primary path (despite zero `Present` hook):**
1. **400-quad hard cap (`cmp rdx, 0x18F` at `0x029E31F6`), shared with the game's own scripts:** While HUD-only (~36 chars = 36 quads) fits comfortably, an MP menu with a Server Browser (e.g., 10 servers × 45 chars + header + settings + IP entry = 500–750 glyphs + drop shadows) **exceeds 400 quads and silently drops glyphs**.
2. **Requires undocumented `grcTexture` creation internals (`0x0034BEB0`, `0x01D5A370`, `0x05C061F0`, `0x01D5A3E0`):** VISE had to disable its small-element picture gate hooks because they faulted at boot (`0xc0000096`, `VISE/core/src/game_ui.cpp:103-106`), and feeding a synthetic `grcTexture*` directly into `0x03C34710` has never been tested in-game.
3. **Frame-phase & pause fragility:** Slots must be pushed every game frame on the main thread before `[0x0A210D10]` flips. Our `main_tick_callsite` (`0x00B0C9BD` → `0x02370F50`, `src/hook.rs:8318`) stops executing while `g_is_game_paused == 1`, whereas `pause_safe_tick_callsite` (`0x00B0BED4` → `0x00B0C990`, `src/hook.rs:8634`) runs while paused but may race or fail to drain the `0x092C76F0` render buffer.

*(It remains a valid experimental zero-Present-hook fallback for HUD-only if DXGI hooking is ever unavailable; see §6 Test T1.)*

### 1.4 How ViceHook Implements `drawText` and `drawRect`

Inspection of [`0x000NULL/vicehook/src/overlay.cpp`](https://github.com/0x000NULL/vicehook/blob/main/src/overlay.cpp) (`lines 1–341`):
- **Mechanism:** ViceHook does **not** call any game drawing native. It spawns a dedicated `overlayThread` (`overlay.cpp:173-270`) that creates a click-through Win32 popup window owned by the game HWND:
  ```cpp
  WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST
  ```
  (`overlay.cpp:224-227`).
- **Rendering:** `paint()` (`overlay.cpp:132-171`) binds an `ID2D1DCRenderTarget` to a full-client 32-bit premultiplied DIB (`CreateDIBSection`, `overlay.cpp:249-258`), draws `RECT_` (`FillRectangle`), `TEXT_` (DirectWrite `Segoe UI` SemiBold, creating & releasing a fresh `IDWriteTextFormat` per text item, `overlay.cpp:154-168`), and `IMAGE_` (WIC), then pushes the full DIB to DWM via `UpdateLayeredWindow(..., ULW_ALPHA)` (`overlay.cpp:266`).
- **Idle / dirty optimization:** `overlayEndFrame()` (`overlay.cpp:298-304`) checks `if (g_building == g_published) return;` so unchanged frames trigger **zero** repaints; when `items.empty()` or the game loses focus, it calls `ShowWindow(overlay, SW_HIDE)` (`overlay.cpp:231-235`).
- **Pros:** Zero `Present` hook, zero D3D12 state risk, works on borderless windows (LarpCity's `Alt+Enter` is borderless fullscreen, confirmed in `larp.exe`).
- **Cons (why we should NOT use this as primary):**
  1. A full-screen `WS_EX_LAYERED` window over a borderless DX12 game **breaks DirectFlip / MPO (Multi-Plane Overlay)**, forcing DWM to alpha-composite the entire 1440p/4K backbuffer every frame (~1 frame added latency and ~3–8% GPU hit on some setups).
  2. **Invisible to OBS Game Capture** (captures the game swapchain, not sibling layered windows) and breaks if any user runs exclusive fullscreen.
  3. Full-client DIB (`14.7 MB` at 1440p, `33.2 MB` at 4K) is cleared & transferred to DWM on every ping-string change.

### 1.5 Threading & Frame Phase: How GotTwoApples Calls `scrThread`-Free Inner Functions

GotTwoApples (`menyoo-dx12-src`) never hooks `scrThread` (`0x03DE2550`) and never invokes raw native handlers with `scrNativeCallContext`. Instead:
- **`RvaTable` (`src/trainer.rs:958-1080`)** loads direct inner-function RVAs from `config/rvas.json`.
- **Two 5-byte `E8 rel32` main-thread hooks (`src/hook.rs:8306-8345, 8634, 9813`):**
  - `main_tick_callsite = 0x00B0C9BD` (`E8 8E 45 86 01` → `0x02370F50`, verified in `game_scarlett_master.exe`) runs once per gameplay frame on the game main thread (`menyoo_main_tick_trampoline`).
  - `pause_safe_tick_callsite = 0x00B0BED4` (`E8` → `0x00B0C990`) runs even when `g_is_game_paused == 1`.
- **Example pattern (`src/hook.rs:39412-39538`):** Co-op blips call inner `CScriptResource_Blip` functions (`0x015446D0` `blip_lookup_handle`, `0x029E9CB0` `blip_override_colour_inner`, `0x0375E010`/`0x00C1B770`/`0x00C1B950` text, `0x029E97C0`/`0x029E9930` ctors, `0x058EF0B0`/`0x01AAEF80` destroy/dtor) directly via `extern "system" fn` transmutes on `base + rva` with 16-byte aligned `trainer::Vec4A` / `ScriptResourceBlip` structs — **zero `scrThread` TLS**.
- **Rule for GotTwoApples MP:** Any game-engine function we call from the main-tick hook (like optional Type-11 feed toasts `0x01390610` + `0x05A7A070` or `PAD::DISABLE_CONTROL_ACTION` inner `0x04BED290` with `padIndex=0`) **must** be verified free of `0x00A54D90` (`GetCurrentGtaScriptHandler`) and `gs:[0x58]` script-VM TLS.

---

## 2. VISE Game-UI Assessment (Without VISE's Loader)

Audited [`letilav0/VISE`](https://github.com/letilav0/VISE) (`docs/ui/README.md`, `docs/ui/c-abi.md`, `docs/ui/hud.md`, `docs/ui/prompts.md`, `docs/ui/pause-settings.md`, `core/src/game_ui.cpp`, `core/src/hud_hint.cpp`, `core/src/objective_text.cpp`) and cross-checked with `docs/research/vise/NOTES.md:99-153`.

### 2.1 Can We Call `vise_gameui_api_v1` Without VISE's Loader?

**No.** `vise_gameui_api_v1` (`docs/ui/c-abi.md:10-55`) is an in-process function-pointer table supplied by VISE's core DLL (`core/src/core_dll.cpp`), and every call checks that it is running inside VISE's hooked script thread (`docs/ui/README.md:84-87`: *"A call from the render/UI thread ... returns `VISE_ERR_UNAVAILABLE`"*). Without VISE's loader, that C ABI does not exist.

### 2.2 Can We Call the Underlying `1.0.2.1` Game Surfaces Directly?

All 50 symbol byte patterns in `core/src/game_ui.cpp:128-258` match `game_scarlett_master.exe` (`docs/research/vise/NOTES.md:101-103`), **however** VISE itself explicitly warns (`docs/ui/README.md:75-77`):
> *"This work was built and byte-checked but not launched with the game. Which surfaces are verified by bytes only: all of them... treat 'implemented' as 'address-checked and code-reviewed', not 'seen drawing'."*

Surface-by-surface verdict for GotTwoApples MP:

| VISE Game-UI Surface | Underlying `1.0.2.1` RVAs (`core/src/game_ui.cpp`) | Callable Without VISE / `scrThread`? | Verdict for GotTwoApples MP |
|---|---|---|---|
| **Type-11 Toast** (`toast`) | `0x01390610` (`hud_manager_getter`), `0x05A7A130` (ctor), `0x00C1B970` (`set_string`), `0x01CA1CD0` (`post`) — **already wrapped by game's own `0x05A7A070` / `0x05A79F60`** (`rvas.json:536`) | **YES** (2 RVAs: `0x01390610` + `0x05A7A070`, zero `scrThread` TLS, zero manual struct alloc) | **Optional bonus ONLY for transient join/leave/error toasts.** Cannot hold persistent top-left/bottom-right text or a menu. |
| **Other HUD Notices** (`tip` 4, `banner` 0, `big` 1, `choice` 7, `card` 12) | 15 symbols (`core/src/game_ui.cpp:49-63`, lock `0x0AAD44E0`/`0x00004B40`/`0x04D9DAB0`, alloc `0x04F97130`, ctors `0x0587B1A0`/`0x0237E6E0`/...) | **YES** (TLS-free queue), but 15 RVAs & untested in-game | **SKIP:** All are animated timed cards/boxes with fixed slots. Type-7 choice input rows never drew (`docs/ui/README.md:43`). |
| **Prompts & Groups** (`prompt_show`, `group_show`) | `HUD::_UI_PROMPT_*` natives (`0x0451D0A0`) + `0x029E8D30`, `0x00508D30` | **NO** — `0x0451D0E4` calls `0x00A54D90` (`scrThread` TLS required) | **SKIP:** Needs `scrThread`, vanishes on script exit, `group_show` only drew flat bottom-right prompts with no menu (`docs/ui/prompts.md:23-24`). |
| **Pause Rows & Settings Rows** (`pause.row_add`, `settings.row_add`) | 14 symbols + 4–6 inline detours (`0x04062610`, `0x057E5AB0`, `0x00591110`, `0x022BEE30`, `0x0239E0A0`, `0x023A7A20`, `docs/ui/pause-settings.md`) | Technically yes via detours, **high crash risk**, untested in-game | **SKIP:** Caps at 4 pause rows (which only open modal alert pages) or 8 bool switches in Display Settings. Cannot build a Server Browser or Join-by-Link input. |
| **Alert Pages** (`page_show`) | 6 symbols + 2 inline detours (`0x037580D0` text hook, `0x02358620` button event, `0x053D54B0`, `0x023598B0`) | Technically yes via detours | **SKIP:** Full-screen blocking modal alert with max 5 buttons — wrong UX for a plain non-blocking MP menu. |
| **Objective Text** (`core/src/objective_text.cpp`) | `UILOG` manager `0x05809FC0`, `0x01504870`, `0x01503450`, `0x01A309E0` | **YES** | **SKIP:** Bottom-center mission subtitle bar only; fights game objectives. |

*(License note: if any code/layouts are ever ported from VISE, preserve MIT notice `Copyright (c) 2026 letilav0` per `docs/research/vise/NOTES.md:251-259`. Using only the 2 binary-verified RVAs `0x01390610` + `0x05A7A070` in clean Rust has zero VISE code dependency.)*

---

## 3. Minimal Overlay Design (Cheapest Possible Architecture)

### 3.1 Why Today's Trainer Overlay Costs FPS

Auditing `src/render.rs`, `src/gpu.rs`, `src/d3d12_quad.rs`, and `src/lib.rs` pinpoints **four** concrete costs in the existing trainer renderer that GotTwoApples MP must avoid:

1. **Full-resolution CPU pixel buffer + 4-slot upload ring (`src/render.rs:826-857`, `src/gpu.rs:495-655`):**
   - `Canvas::pixels` is `width × height × 4` bytes (**8.3 MB** at 1080p, **14.7 MB** at 1440p, **33.2 MB** at 4K), backed by a `DEFAULT` texture plus `UPLOAD_RING = 4` persistently mapped staging buffers (**59 MB** staging at 1440p, **133 MB** at 4K).
2. **Single union dirty-rect defeats partial uploads for two-corner HUDs (`src/render.rs:833, 950-954, 2957`):**
   - `Canvas::dirty_rect` tracks **one** bounding box. Drawing top-left (`18, 14`) **and** bottom-right (`1840, 1050`) expands `last_upload_rect` to **`[18, 14, 1900, 1068]` (~98% of the entire screen!)**. Every 400 ms ping refresh clears, redraws, memcpys, and `CopyTextureRegion`-uploads ~14.4 MB at 1440p (or ~32.5 MB at 4K).
3. **Whole-string GDI rasterization cache misses on changing numbers (`src/render.rs:146, 202-245, 639-702`):**
   - `fnv1a_text_key` hashes the **entire** formatted string. When `"46 ms · 3/8 · Host: Tide"` changes to `"47 ms · 3/8 · Host: Tide"`, it misses `glyph_cache`, invoking Win32 GDI `DrawTextW` into the `1600×256` scratch DIB (`TEXT_SCRATCH_W × TEXT_SCRATCH_H`) plus an `O(r²)` CPU outline dilation loop.
4. **Fullscreen alpha-blended quad every frame (`src/d3d12_quad.rs:34-44, 317-328`, `src/gpu.rs:824-830`):**
   - Even on unchanged frames (`dirty_pixels == None`), `record_fullscreen_quad` shades **every pixel on screen** (`3.69M` px at 1440p, `8.29M` px at 4K) reading the full-screen BGRA texture and alpha-blending `alpha = 0` over 99.8% of the backbuffer.

### 3.2 Recommended Minimal MP Overlay: Tiny Glyph Atlas + Single Instanced Draw

Because the person explicitly wants **plain small text** (`46 ms · 3/8 · Host: Tide` top-left, `MP 1.0.0` bottom-right) and a **plain flat 5-item MP menu** (no pills, no gradients, no glow, no rounded corners), the entire MP UI reduces to **glyph quads + flat solid rectangles** in **one** D3D12 PSO and **one** draw call:

| Component | Design | Memory / Bandwidth |
|---|---|---|
| **Glyph Atlas Texture** | One **`256×128` `DXGI_FORMAT_R8_UNORM`** `DEFAULT`-heap texture containing printable ASCII `0x20..0x7E` + `·` (`U+00B7`) + `>` at 16px (or `256×256` for crisp 14px + 18px DPI tiers), **plus a `2×2` opaque `0xFF` white block at `(0,0)`** so flat rects sample the same texture. | **32 KiB VRAM** (64 KiB for 2 sizes). Uploaded **ONCE** at device init. **0 B/frame** thereafter. |
| **Font source** | **Option 1 (zero Win32 font deps):** Embed a clean pre-baked 16px grayscale sans-serif bitmap atlas (`~10 KiB` compressed / `32 KiB` raw in `.rdata`) with kerning/advance table. **Option 2:** One-time 0.5 ms DirectWrite/GDI bake of `Segoe UI` (14px/18px) at init into the 32 KiB `R8_UNORM` atlas. Either way: **0 GDI calls per frame**, **0 string cache misses when ping changes**. | ~10–32 KiB static or 0.5 ms once at boot. |
| **Instance Buffer** | `UPLOAD`-heap ring (`4` slots × `512` quads × `32 B` = **64 KiB total**; `512` quads covers HUD + a full 12-row server browser). Each `QuadInstance` (`32 B`): `pos_px: [f32; 2]`, `size_px: [f32; 2]`, `uv_min: [u16; 2]`, `uv_max: [u16; 2]` (normalized `0..65535`), `rgba: u32`, `flags: u32` (`bit 0 = 1px shadow`). | **0 B copied on unchanged frames** (`slot_gen[slot] == ui_gen`). On text/menu change: **~1.1 KiB** (HUD-only, 36 quads) or **~10 KiB** (menu open, ~320 quads). |
| **Single Draw Call & Shader** | `IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP)` + **`DrawInstanced(4, quad_count, 0, 0)`** reading `StructuredBuffer<QuadInstance> gQuads : register(t1)` + `Texture2D<float> gAtlas : register(t0)`. VS expands `SV_VertexID` (0..3) directly into exact pixel-aligned NDC quad corners (`pos_px / viewport_px`). PS samples `a = gAtlas.Sample(gSamp, uv)`; if `flags & 1` (text), does 1 extra tap at `uv - texel_step` for a subtle 1px dark drop-shadow (legible over bright sky with **no** box/pill and **no** extra shadow instances!). | **1 draw call**, **0 vertex buffer**, **0 index buffer**, **0 fullscreen overdraw** (shades only ~5,000 px HUD-only vs 3,686,400 px fullscreen = **~740× less pixel fillrate** at 1440p). |
| **HDR10 / scRGB / SDR** | Reuse `normalize_rtv_format` (`src/d3d12_quad.rs`) + root constant `float4 gViewportAndWhite` (`1/w, 1/h, sdr_white_scale, is_hdr10`): scales RGB by `2.5` (~200 nits) on `R16G16B16A16_FLOAT` scRGB or PQ-encodes on `R10G10B10A2_UNORM` HDR10. | 4 root 32-bit constants (0 CBV allocs). |
| **Idle Bypass & HookHub Sharing** | Lock-free `AtomicU32` `QUAD_COUNT == 0` check before acquiring swapchain lock or recording any commands (`0.000 ms`, preserves DLSS/FSR Frame Generation). When both Trainer and MP are loaded, **HookHub (Spike S1)** owns the single `Present` hook, issues **one** `PRESENT → RENDER_TARGET` barrier, calls Trainer's pass (if visible) and MP's single `DrawInstanced(4, N, 0, 0)` into the **same command list**, then **one** `RENDER_TARGET → PRESENT` barrier and **one** `ExecuteCommandLists`. | Eliminates duplicate `CommandQueue::ExecuteCommandLists` + `Signal` + backbuffer barriers when both DLLs are active. |

#### Exact Layout Mapping to User Requirements
- **Top-left HUD (connected, menu closed or non-overlapping):** Plain `14px` text at `(14, 12)` logical 1080p (scaled cleanly by `round(h / 1080)` or continuous scale): `46 ms · 3/8 · Host: Tide` in off-white `(235, 240, 245, 220)` with 1px shader shadow `(0, 0, 0, 140)`. No pill, no border, no background rect. Polls MP status at **2 Hz (500 ms)** — zero work on 29 of 30 frames at 60 FPS!
- **Bottom-right version tag (connected, or always when MP DLL loaded — configurable):** Plain `12px` text at `(w - text_w - 14, h - 22)`: `MP 1.0.0` in muted white `(210, 215, 222, 165)` with 1px shader shadow.
- **Plain MP Menu (when open):** Single flat dark translucent rect (`Rgba(12, 14, 18, 200)`, 1 solid-white-texel quad), `1px` flat separator line (`1` quad), flat highlight bar on the selected row (`1` quad), plain text rows:
  1. `Server Browser` (expands to plain list: Name / Players / Ping)
  2. `Host` (toggle/start host + copy invite link)
  3. `Join by Link or Address` (inline text prompt with `Ctrl+V` clipboard paste)
  4. `Settings` (player name, HUD visibility, MP toggle key, native join toasts)
  5. `Leave` (when connected)
- **Auto-hide:** Reuse the cheap read-only RVA checks from `docs/research/hud/NOTES.md:96-100` (`g_is_game_paused` `0x07446278`, `local_player_ped == 0` `0x0AB56E38`), polled at 2 Hz.

---

## 4. Menu Interaction, Input Suppression & MP Key Audit

### 4.1 Reading Input (Keyboard + Controller)

1. **Keyboard (125 Hz lightweight poller, zero mutex while closed):**
   - Call genuine unhooked `user32!GetAsyncKeyState` resolved via `GetProcAddress` (`src/lib.rs:741-758, 803-810`) so our own IAT/WndProc suppression hooks never blind the MP menu.
   - Gate all polling on foreground window PID (`GetForegroundWindow` + `GetWindowThreadProcessId`, `src/lib.rs:1412-1421`).
   - For **Join by Link or Address** and **Settings → Name**, reuse GotTwoApples's keyboard-layout-aware `ToUnicodeEx(..., flag = 4)` + `Ctrl+V` clipboard paste (`src/lib.rs:771-800, 1601-1657`) so `:`, `/`, `[`, `]`, `.`, `-` work on every international layout (essential for IPv6 and `trycloudflare.com` links).
   - Navigation keys when MP menu is open: `Up/Down` (or `Num 8/2`), `Left/Right` (or `Num 4/6`), `Enter` (`Num 5`) = Select, `Backspace` / `Esc` (`Num 0`) = Back / Close.
2. **Controller:**
   - **Under LarpCity (`LARP_TRAINER=1`, `larp-gwh/bin/launch.ps1:48`):** Read the unified GameInput button bitmask directly from LarpCity's shared page at **`0x5A52_4F58_0000`** (`page.buttons` at `+0x08`, `src/larp_hold.rs:18-37`)! Because Larp reads both DualSense (raw HID) and Xbox (XInput) in its own input thread and writes the normalized bitmask to `page.buttons`, reading `+0x08` supports Xbox + PlayStation automatically with **zero** extra `XInputGetState` or `winmm` calls.
   - **Fallback (non-Larp / ViceHook):** Unhooked `XInputGetState` (`xinput1_4.dll`) + `winmm!joyGetPosEx` with 1 Hz disconnected backoff (`src/lib.rs:1106-1310`).
   - Navigation buttons when MP menu is open: `D-Pad Up/Down/Left/Right`, `A`/`Cross` = Select, `B`/`Circle` = Back / Close, with `630 ms` initial repeat / `55 ms` hold repeat (`PressTimer`, `src/lib.rs:582-707`).

### 4.2 Stopping the Game from Reacting While the MP Menu Is Open

A 4-layer strategy guarantees the game never reacts on either keyboard or controller, whether running under LarpCity, standalone, or alongside GotTwoApples Trainer:

#### Layer 1 — LarpCity Shared Page (`0x5A52_4F58_0000`) — CRITICAL Multi-DLL Discovery
Disassembly of `larp.exe` (`LarpCity v1.2.4`, `crates/larp-hle/src/modules/gameinput.rs`, `menu_share`) at `0x006FCFA0..0x006FD0FF` proves the exact host semantics:
```asm
0x006fcfd3: mov  dword ptr [rdx + 8], ecx    ; publishes host pad bitmask to page.buttons
0x006fcfd6: mov  ecx, dword ptr [rdx + 0xc]  ; loads page.menu_open
0x006fcfd9: cmp  ecx, 1                      ; STRICT EQUALITY `menu_open == 1` (NOT `!= 0`!)
0x006fcfdc: jne  0x6fd0b6                    ; any value other than 1 disables hold!
0x006fcfe2: mov  esi, dword ptr [rdx + 0x10] ; checks page.heartbeat changed within 1.0 s
...
0x006fd0de: mov  eax, 0xfcc                  ; masks LARP_HELD_BUTTONS = 0x0FCC from the game
```
- **`0x0FCC` holds:** `A (0x0004) | B (0x0008) | D-Pad Up/Down/Left/Right (0x0040..0x0200) | LB (0x0400) | RB (0x0800)` — **exact match** for MP menu navigation AND the `RB + D-Pad Right` toggle chord!
- **Post-close release latch:** Keep `src/larp_hold.rs:26, 130-140`'s `1500 ms` release latch while any bit in `0x0FCC` remains down after closing the menu, so letting go of `B` or `RB + D-Pad Right` never leaks into the game.
- **CRITICAL Multi-DLL Coordination Rule:** Because `larp.exe` checks `cmp ecx, 1` (strictly `== 1`), Trainer (`dxgi.dll`) and MP (`gottwoapples_mp.dll`) **cannot** use `menu_open` as a refcount (`2`) or bitmask (`3`) — doing so immediately breaks the hold! And if Trainer calls `menu_open.store(0)` when closing while MP is open, it kills MP's hold.
  - **Fix (via HookHub, Spike S1):** HookHub owns the sole `larp_hold` writer behind an internal `HOLD_OWNERS: AtomicU32` (`bit 0 = Trainer`, `bit 1 = MP`), writing `1` while `HOLD_OWNERS != 0` and `0` only when `HOLD_OWNERS == 0` (plus mutual exclusion: opening MP automatically closes Trainer and vice versa). When MP runs standalone without Trainer/HookHub, MP drives `0x5A52_4F58_0000` directly.

#### Layer 2 — Keyboard Suppression (`WndProc` + Host PE IAT Hooks)
- `LARP_TRAINER=1` holds **controller** buttons only; LarpCity's MnK translator still reads Win32 keyboard input (`WndProc` / `GetAsyncKeyState` / `GetRawInputData`).
- Reuse `proxy/src/lib.rs:1959-2205, 2612-2762`'s exact proven interception (`GWLP_WNDPROC` subclass + PE IAT hooks on `GetAsyncKeyState`, `GetKeyState`, `GetKeyboardState`, `GetRawInputData`), shared via HookHub's filter callback chain so Trainer and MP never overwrite each other's `WndProc` or IAT slots:
  - **Always (even closed):** block the MP toggle key (`F11`) so it never reaches the host/game.
  - **While MP menu is open (navigation):** block `Up/Down/Left/Right` (`0x25..=0x28`), `Enter` (`0x0D`), `Backspace` (`0x08`), `Esc` (`0x1B`), and `Numpad 0/2/4/5/6/8` (`0x60, 0x62, 0x64..=0x66, 0x68`), plus a 50–500 ms close latch (`src/lib.rs:136-137, 233-253`) so pressing `Esc` to close the MP menu does **not** pop GTA VI's Pause Menu on the same frame!
  - **While typing in Join-by-Link / Name prompt:** block the entire keyboard (`0x08..=0xFE`) + `WM_CHAR`/`WM_SYSCHAR` (`src/lib.rs:2065-2070, 2273-2278`) so typing an IP or URL never walks/shoots/pauses in-game.

#### Layer 3 — Non-Larp / ViceHook Controller Fallback
- If the `0x5A52_4F58_0000` page is absent (non-Larp runner or `LARP_TRAINER=0`):
  - If loaded under ViceHook (`.asi`), call `blockGameInput(VH_BLOCK_KEYBOARD | VH_BLOCK_PAD_NAV)` (`vicehook/src/input.cpp:115`) every tick while the MP menu is open.
  - Otherwise, fall back to the host PE IAT hooks on `xinput1_4.dll` / `xinput9_1_0.dll` / `xinput1_3.dll` (`XInputGetState`, `#100`) and `hid.dll` (`HidP_GetUsageValue`, `HidP_GetUsages`) as in `proxy/src/lib.rs:2208-2378`.

#### Layer 4 — Optional Game-Native Defense-in-Depth (`PAD::DISABLE_CONTROL_ACTION`)
- Disassembly of `PAD::DISABLE_CONTROL_ACTION` (`0x04BC94F0` → `E8 @ 0x04BC951E` → **`0x04BED290`** → `0x00A335D0` → `0x00A335F0` → `0x0198C8A0`) confirms it is **100% `scrThread`-free for `padIndex = 0` (`PLAYER_CONTROL`)**! (Note: `padIndex = 1` calls `0x007C8580` → `0x04EC8B40` which touches `gs:[0x58]` TLS — always pass `padIndex = 0`.)
- Similarly, `PAD::IS_CONTROL_JUST_PRESSED` (`0x04BCF540` → `E8 @ 0x04BCF566` → **`0x04BE8280`**) and `PAD::IS_CONTROL_PRESSED` (`0x04BCF600` → `E8 @ 0x04BCF626` → **`0x00B1AFB0`**) are `scrThread`-free for `padIndex = 0`.
- Calling `0x04BED290(0, action_hash, 1)` from `main_tick` is **not** needed when Layers 1+2 are active, and `0x04BED290` requires exact `1.0.2.1` 32-bit `INPUT_*` action hashes (not GTA V numeric indices), so keep Layers 1+2 as primary and treat `0x04BED290` as an optional future backup (see §6 Test T4).

---

### 4.3 MP Toggle Key Audit: Why `F9` Conflicts & Recommended Key

Checking **every** F-key and controller chord across LarpCity v1.2.4 (`larp.exe` binary strings + `larp-gwh/README.txt:64` + `larp-gwh/options.ini:12` + `controls.example.ini:5`), GotTwoApples (`src/config.rs:420-430, 812`, `src/lib.rs:1438, 1885`), ViceHook (`menu/menu.cpp:3-6`), and VISE (`plugins/vise-menu/src/menu_settings.hpp:42-55`):

| Key / Chord | LarpCity v1.2.4 (`larp.exe`) | GotTwoApples Trainer | ViceHook / VISE | GTA VI (`controls.example.ini`) | Status |
|---|---|---|---|---|---|
| **`F1`** (`0x70`) | Free | Free | Free | Free | Free (far left; easy to bump near `Esc`) |
| **`F2`** (`0x71`) | Free | Free | **Taken** (`vise-mnk`) | Free | Conflict with `vise-mnk` |
| **`F3`** (`0x72`) | **Free** | **Free** | **Free** | **Free** | **FREE (Good Alt)** |
| **`F4`** (`0x73`) | Free | Free | **Taken** (ViceHook `ViceMenu` + VISE `vise-menu`) | Free | Conflict with ViceHook & VISE |
| **`F5`** (`0x74`) | **TAKEN** (`mouse: force on-foot mode toggled (F5)`) | Free | Kerosene | Free | **CONFLICT (LarpCity)** |
| **`F6`** (`0x75`) | Free | **TAKEN** (Waypoint TP / `Shift+F6` Manager, `src/lib.rs:1438`) | Kerosene | Free | **CONFLICT (Trainer)** |
| **`F7`** (`0x76`) | **TAKEN** (`first-person view`, `README.txt:64`) | **TAKEN** (Default trainer menu, `src/config.rs:812`) | Kerosene | Free | **CONFLICT (Trainer + LarpCity)** |
| **`F8`** (`0x77`) | **TAKEN** (`vehicle camera auto-center cycled (F8)`) | Classic Menyoo alt | Kerosene | Free | **CONFLICT (LarpCity)** |
| **`F9`** (`0x78`) *(assumed)* | **TAKEN** (**Performance panel**, `README.txt:64`, `options.ini:12`, `larp.exe` 25 refs) | Free | Free | Free | **CONFLICT (LarpCity v1.2.4!)** |
| **`F10`** (`0x79`) | **TAKEN** (**Settings menu**, `README.txt:64`, `controls.example.ini:5`) | Free | Free | Free | **CONFLICT (LarpCity)** |
| **`F11`** (`0x7A`) | **FREE** (`larp.exe` uses `Alt+Enter` for borderless fullscreen) | **FREE** | **FREE** (only optional Kerosene quick slot) | **FREE** | **FREE — RECOMMENDED PRIMARY** |
| **`F12`** (`0x7B`) | Free | Free | Free | Free | Avoid (Steam screenshot / WinDbg break) |
| **`RB + D-Pad Left`** (`0x0800 \| 0x0100`) | Free (in `0x0FCC`) | **TAKEN** (Trainer toggle, `src/lib.rs:1885`) | Free | Held by `larp_hold` | **CONFLICT (Trainer)** |
| **`RB + D-Pad Right`** (`0x0800 \| 0x0200`) | **FREE** (already in `0x0FCC`) | **FREE** | **Taken ONLY if `ViceMenu.asi` is loaded** (`vicehook/menu/menu.cpp:5`) | Held by `larp_hold` | **RECOMMENDED PAD CHORD** (configurable alt: `LB + D-Pad Right` `0x0400 \| 0x0200`) |

**Proposal:**
- **Default keyboard key:** **`F11` (`VK_F11 = 0x7A`)**, configurable in `mp.ini` (with **`F3` (`0x72`)** as the documented second choice if a user prefers F11 untouched). Do **not** default to `F9`, because LarpCity v1.2.4 actively binds `F9` to its performance/VRAM overlay (`larp-gwh/README.txt:64`, `larp-gwh/options.ini:12`).
- **Default controller chord:** **`RB + D-Pad Right` (`0x0800 | 0x0200`)**, configurable in `mp.ini` (alt `LB + D-Pad Right` `0x0400 | 0x0200` for users who also load ViceHook's `ViceMenu.asi`). Both chords are 100% inside LarpCity's `LARP_HELD_BUTTONS = 0x0FCC`.

---

## 5. Recommendation & Per-Frame Cost Estimate

### 5.1 Recommended Architecture

| Role | Chosen Solution | Rationale |
|---|---|---|
| **HUD (`46 ms · 3/8 · Host: Tide` top-left + `MP 1.0.0` bottom-right) & Plain MP Menu** | **Minimal D3D12 Instanced Glyph-Atlas + Flat-Rect pass** via HookHub's shared `Present` hook (Spike S1) | Zero game-native immediate-mode text exists in `1.0.2.1`. Avoids the trainer's 14.7–33.2 MB CPU canvas, single-rect full-screen dirty blowup, per-ping GDI calls, and fullscreen pixel overdraw; avoids ViceHook's DWM/MPO & OBS penalties. |
| **Optional transient join/leave notices** | **Game-native Type-11 feed toast** (`0x01390610` + `0x05A7A070`, 2 RVAs, `scrThread`-free) | Already verified in `config/rvas.json` & `game_scarlett_master.exe`; zero `Present` cost and native game look for rare events. |
| **Menu Toggle & Input Suppression** | **`F11` (alt `F3`) + `RB + D-Pad Right`**, HookHub-coordinated `larp_hold` (`menu_open == 1` only!) + shared `WndProc`/IAT keyboard filter | Avoids LarpCity v1.2.4's `F9` perf-panel collision and prevents two-DLL `menu_open` clobbering on `0x5A52_4F58_0000`. |

### 5.2 Per-Frame Cost Comparison (2560×1440 @ 60–120 FPS, Steady State)

| Option / State | VRAM Footprint | CPU / Frame | PCIe Upload / Frame | GPU / Frame | Notes |
|---|---|---|---|---|---|
| **Existing Trainer Canvas** (`src/render.rs` + `src/gpu.rs` + `src/d3d12_quad.rs`) — *2-corner HUD (TL + BR)* | ~74 MB (14.7 MB tex + 4×14.7 MB upload ring) | ~0.15–0.8 ms on 400 ms ping tick (GDI miss + 14.4 MB clear/copy); ~0.03 ms idle | **~14.4 MB** every 400 ms (~36 MB/s) due to single-rect union | ~0.15–0.35 ms (fullscreen 3.69M-px blend every frame + `CopyTextureRegion`) | Worst case for opposite-corner text. |
| **ViceHook Layered D2D Window** (`UpdateLayeredWindow`) — *HUD-only* | ~15 MB DIB + DWM surface | ~0.00 ms unchanged; ~1–3 ms on 500 ms ping tick (full DIB repaint + `UpdateLayeredWindow`) | Full 14.7 MB DIB to DWM on change | **Breaks MPO/DirectFlip** (~0.3–1.0 ms DWM compose + 1 frame latency) | No `Present` hook, but invisible to OBS Game Capture. |
| **Experimental `DrawSprite_shared_inner`** (`0x03C34710`) — *HUD-only (36 quads)* | ~32 KiB `grcTexture` | ~0.005 ms (36 slot writes in `0x092C76F0`) | 0 B | ~0.01–0.02 ms (batched in game 2D pass) | **Hard cap 400 quads** breaks Server Browser; untested `TxdStore` creation. |
| **Recommended: Minimal D3D12 Glyph-Atlas** — *Disconnected & menu closed* | **96 KiB** (32 KiB atlas + 64 KiB ring) | **0.000 ms** (1 relaxed `AtomicU32` load) | **0 B** | **0.000 ms** (0 barriers, 0 submit; Frame Gen untouched) | Identical zero-cost bypass to `proxy/src/lib.rs:1650`. |
| **Recommended: Minimal D3D12 Glyph-Atlas** — *Connected HUD-only (~36 quads)* | **96 KiB** | **~0.001 ms** unchanged (~0.01 ms twice/sec on ping tick) + ~0.01 ms cmd record | **0 B** (58/60 frames); **1.1 KiB** @ 2 Hz | **~0.005–0.015 ms** shared via HookHub (~0.02–0.04 ms standalone) | 1 draw call, ~5,000 px shaded (**~740× less fillrate** than fullscreen quad). |
| **Recommended: Minimal D3D12 Glyph-Atlas** — *MP Menu + Server Browser Open (~320 quads)* | **96 KiB** | **~0.015–0.03 ms** | **0 B** unchanged; **~10 KiB** on scroll/key | **~0.03–0.05 ms** | Still 1 draw call, ~0.2–0.3% of a 16.6 ms frame. |

---

## 6. Needs In-Game Confirmation (Exact Test Matrix)

Static disassembly cannot verify runtime D3D12 driver/LarpCity interactions or untested engine hooks. Run these exact tests during MP prototype brings-up:

| ID | What Needs In-Game Confirmation | Exact Test Procedure | Pass Criteria |
|---|---|---|---|
| **T1** | **Shared `Present` + single `DrawInstanced` cost & HDR/SDR compatibility** under LarpCity v1.2.4 (1440p, 4K, DLSS/FSR Frame Gen ON/OFF, `LARP_HDR=1` ON/OFF) | Draw `46 ms · 3/8 · Host: Tide` (top-left) and `MP 1.0.0` (bottom-right) with the 32 KiB `R8_UNORM` glyph atlas; toggle `F9` (LarpCity perf panel) and measure frametime delta over 30 s vs MP HUD off, and capture OBS Game Capture frame. | Frametime delta `< 0.1 ms` (within noise); text crisp with legible shadow over bright sky; visible in OBS Game Capture; Frame Gen stays active and clean when disconnected/closed; HDR text not blown out or dim. |
| **T2** | **`F11` + `RB + D-Pad Right` zero conflict & `larp_hold` two-DLL coordination** | Launch LarpCity v1.2.4 (`LARP_TRAINER=1`) with **both** Trainer (`dxgi.dll`) and MP DLL loaded. (1) Press `F9`: verify LarpCity perf panel toggles normally. (2) Press `F11`: verify MP menu opens, LarpCity stays borderless, `Arrows/Enter/Esc/Backspace` do not move ped or open GTA Pause Menu. (3) Open MP menu, then open Trainer (`F7`): verify mutual exclusion keeps `0x5A52_4F58_000C == 1` (never `0` or `2`). (4) Open MP menu with `RB + D-Pad Right`, navigate with D-Pad, close with `B` held 300 ms: verify ped does not crouch/enter cover/switch radio on release. (5) Open Join-by-Link prompt, type `https://test.trycloudflare.com` and paste via `Ctrl+V`: verify zero game actions fire. | All 5 sub-checks pass with 0 leaked game inputs and `page.menu_open` strictly `∈ {0, 1}`. |
| **T3** | **Optional Type-11 native feed toast (`0x01390610` + `0x05A7A070`)** called from `main_tick_callsite` (`0x00B0C9BD`) | Call `mgr = (base + 0x01390610)()` then `(base + 0x05A7A070)(mgr, 4.0f, "Tide joined")` once from `menyoo_main_tick_trampoline` while in free-roam and once while paused (`g_is_game_paused == 1`). | Bottom-left native toast renders `"Tide joined"` cleanly, auto-dismisses after ~4 s, and does not crash if `mgr == null` or paused. |
| **T4** | *(Optional backup only)* **`PAD::DISABLE_CONTROL_ACTION` inner `0x04BED290(0, hash, 1)`** from `main_tick` | Only needed if a non-Larp runner fails IAT/XInput masking. Call `0x04BED290(0, hash, 1)` each `main_tick` with candidate `1.0.2.1` `INPUT_FRONTEND_*` / `INPUT_COVER` hashes while holding the pad button. | Confirmed no crash (TLS-free) and target gameplay action suppressed while held. |
| **T5** | *(Optional experimental only)* **`DrawSprite_shared_inner` (`0x03C34710`)** frame-phase check | Only if a zero-`Present`-hook HUD-only mode is ever desired: resolve an existing loaded `grcTexture*` from `TxdStore` (`0x03C2B660`) and call `0x03C34710` once per frame inside `menyoo_main_tick_trampoline` (`0x00B0C9BD`) with `draw_order = 7` (`0x03C23EE0`). | Sprite appears stably at `(x, y)` without flicker, confirms `0x00B0C9BD` precedes `[0x0A210D10]` flip, and tests behavior when `g_is_game_paused == 1`. |
