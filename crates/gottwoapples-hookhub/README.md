# `gottwoapples-hookhub`

Per-process shared hook hub backed by a 4 KiB named pagefile mapping (`Local\GotTwoApples_HookHub_v1_<pid>`) guarded by `Local\GotTwoApples_HookHub_Init_<pid>`.

Allows `bin\dxgi.dll` (GotTwoApples menu) and `mods\GotTwoApplesMP.dll` (multiplayer mod) to run standalone or co-loaded in the same `larp.exe` process without fighting over:
- `game_scarlett_master.exe` PE base discovery (`title_image_base`),
- `E8 rel32` main-tick (`0x0b0c9bd`), pause-safe (`0x00b0bed4`), and post-camera-update (`0x0a81960`) callsites (via process-owned position-independent x64 stubs walking an atomic callback table — unload-safe),
- DXGI `Present` / `ResizeBuffers` ownership (auto-detected via `dxgi.dll!MenyooDX12ProxyMarker`, with a standalone `larp.exe` DXGI IAT host + late-injection dummy-swapchain fallback when `bin\dxgi.dll` is absent) and single-command-list submission,
- Input suppression (`user32`/`xinput*`/`hid` host IAT hooks + `GWLP_WNDPROC` OR-mask) and `LARP_TRAINER=1` (`0x5A52_4F58_0000`) pad-hold arbitration (keeping `menu_open` strictly `0` or `1` with the 1500 ms release latch).

## Needs In-Game Testing (S1 §5.3)

Unit tests verify the shared mapping layout/versioning, x64 stub execution, priority ordering, foreign `E8` chaining / `E9` rejection, Present dispatch, input OR-masking, and two-DLL `larp_hold` arbitration. The following live scenarios from `docs/research/mp2/s1-loading-hookhub.md` §5.3 still require in-game confirmation on LarpCity:

- **T2 — Standalone DXGI IAT Present capture (no `bin\dxgi.dll`, LarpCity v1.2.4 & v1.3.0):**
  Load `mods\GotTwoApplesMP.dll` with `bin\dxgi.dll` removed. Confirm `ensure_present_host` patches `larp.exe`'s `CreateDXGIFactory1`/`2` IAT slots during `larp::mods`, captures `larp_gpu::host`'s `IDXGISwapChain3` + DIRECT `ID3D12CommandQueue`, maintains 0.00 ms idle passthrough when closed, and drains cleanly across `ResizeBuffers` / `Alt+Enter` borderless toggles (and verify the late-injection dummy-swapchain fallback when injected after swapchain creation).
- **T3 — Co-loaded `bin\dxgi.dll` + `mods\GotTwoApplesMP.dll`:**
  Launch with both DLLs present. Confirm:
  1. `GotTwoApplesMP.dll` sees `MenyooDX12ProxyMarker` and defers DXGI hosting to `bin\dxgi.dll`;
  2. Whichever DLL locates `game_scarlett_master.exe` first publishes `title_image_base` so the second DLL attaches immediately with no 55 s timeout;
  3. `MainTick`, `PauseSafeTick`, `CamUpdate` (trainer FP/FreeCam overrides before MP 3D nametags), and single-submit `Present` all run in priority order;
  4. Opening/closing either menu independently (including `F11` / `RB + D-Pad Right` and `F7` / `RB + D-Pad Left`) keeps `0x5A52_4F58_000C` (`menu_open`) strictly in `{0, 1}` without fighting, and preserves the 1500 ms release latch.
- **T4 — Coexistence with `ViceHook.dll` + `Kerosene.asi` (and ReShade / OptiScaler):**
  Launch with `mods\ViceHook.dll` + `mods\Kerosene.asi` + `mods\GotTwoApplesMP.dll` (both with and without `bin\dxgi.dll`). Confirm zero duplicate loads on v1.2.4 and v1.3.0, zero crashes, ViceHook's Direct2D layered window and our DX12 Present overlay both render cleanly in borderless mode, and ReShade/OptiScaler chain cleanly over the standalone DXGI IAT hook.
