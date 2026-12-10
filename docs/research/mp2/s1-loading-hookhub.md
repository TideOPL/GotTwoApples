# MP Spike S1: Loading `GotTwoApplesMP.dll` & Shared `hookhub` Architecture

> **Scope & Provenance:** Research-only architecture spike (zero code changes).
> - **Codebase audited:** `E:\Gta 6 xbox\menyoo-dx12-src` (`proxy/src/lib.rs`, `src/hook.rs`, `src/lib.rs`, `src/larp_hold.rs`, `src/plugins.rs`, `config/rvas.json`, `docs/INSTALL.md`, `docs/research/vise/NOTES.md`).
> - **LarpCity binary audited:** `E:\Gta 6 xbox\larp-gwh\bin\larp.exe` — official **LarpCity v1.2.4** (`release/v1.2.4`, commit `00af3db58c7dd218888584cac1f94c7232286f49`, SHA-256 `81C91BD9CB52651537B29D1D1E05B83B15B553514357D7AD21EEED4DB2C8F897`), plus backups `v1.1.6`–`v1.1.12` and live `larp-gwh/logs/play.log`. *(Note: `G:\GTA 6 Xbox\LarpCity\bin\larp.exe` sits outside this workspace's sandbox; the in-workspace binary is the identical official v1.2.4 release. LarpCity v1.3.0 specifics come from `github.com/larpcity/larp` Issue #2740 and user-supplied v1.3.0 log lines, and are explicitly marked for live confirmation on a v1.3.0 install.)*
> - **Third-party references:** `github.com/larpcity/larp` (Issue #2740), `github.com/0x000NULL/vicehook`, `github.com/ACDevkit/vicehook` (`larp-support`), and `github.com/ACDevkit/Kerosene` (`docs/ADDONS.md`, `include/kerosene_addon.h`).

---

## Executive Verdict

1. **Ship `GotTwoApplesMP.dll` as a plain Rust `cdylib` with a `.dll` extension (NOT `.asi`) in `<LarpRoot>\mods\GotTwoApplesMP.dll`.**
   - Binary disassembly of LarpCity's `apps\larp\src\mods.rs` (`0x000c71e0..0x000cc4d9`) proves LarpCity loads `.dll` files directly via `LoadLibraryW` across v1.1.6–v1.2.4 and v1.3.0, calls **no** custom export (only `DllMain`), and runs **before** `game_scarlett_master.exe` is mapped and ~15–20 s **before** `larp_gpu::host` creates the DXGI factory and swapchain.
   - Using `.dll` instead of `.asi` guarantees `GotTwoApplesMP.dll` loads **exactly once** whether standalone, alongside our `bin\dxgi.dll` proxy, or alongside `mods\ViceHook.dll` + `mods\Kerosene.asi` — completely sidestepping the LarpCity v1.2.4 `.asi` double-load bug (`larpcity/larp#2740`) and ViceHook's `%TEMP%\ViceHook\` file-copy relocation.
2. **Do NOT replace our callsite hooks with a ViceHook script fiber.**
   - ViceHook detours `PLAYER::PLAYER_PED_ID` (zero collision with our `0x0b0c9bd` / `0x00b0bed4` / `0x0a81960` callsites) and draws on a separate Direct2D layered window (zero collision with `IDXGISwapChain::Present`). Running our raw-RVA game calls inside a ViceHook fiber would introduce `scrThread` TLS contamination, pause/cutscene stalls, fiber-stack risks, 1-frame nametag camera lag, and an unnecessary hard dependency on ViceHook.
3. **Share callsites, DXGI `Present`, `title_image_base`, and input suppression through a small `crates/gottwoapples-hookhub` crate backed by a per-process named pagefile mapping (`Local\GotTwoApples_HookHub_v1_<pid>`).**
   - Callsite stubs live in process-owned `VirtualAlloc` near-memory and walk a fixed atomic callback table in the shared mapping, making **unload safe even if the first DLL unloads**.
   - Present ownership is resolved race-free using our existing `dxgi.dll!MenyooDX12ProxyMarker` export (`proxy/src/lib.rs:95`): when `bin\dxgi.dll` is present, it owns Present; when standalone, `GotTwoApplesMP.dll`'s `hookhub` patches `larp.exe`'s `dxgi.dll!CreateDXGIFactory1`/`2` IAT slots during the ~15–20 s window before `larp_gpu::host` calls them (with a dummy-swapchain fallback only for late injection). Both DLLs record into **one** shared command list submission per frame, preserving our **0.00 ms idle passthrough**.
4. **Standalone input works without `dxgi.dll`:** Reading keyboard and pads already bypasses `dxgi.dll` (`src/lib.rs:741-1310`). Moving host IAT keyboard/RawInput suppression, `WndProc` subclassing, and `LARP_TRAINER=1` (`0x5A52_4F58_0000`) pad-hold arbitration into `hookhub` prevents two DLLs from fighting over `menu_open` and gives standalone MP identical input isolation.

---

## 1. LarpCity Mods Loader (`apps\larp\src\mods.rs`)

### 1.1 Binary & Import Evidence (`larp.exe` v1.2.4)

Inspecting `E:\Gta 6 xbox\larp-gwh\bin\larp.exe` (PE32+, `ImageBase = 0x140000000`, `.text` VA `0x1000`, `.rdata` VA `0xaf6000`):
- **Relevant PE imports of `larp.exe`:**
  - `kernel32.dll`: `LoadLibraryW`, `LoadLibraryA`, `LoadLibraryExW`, `LoadLibraryExA`, `GetProcAddress`, `GetModuleHandleW`, `GetModuleHandleA`, `GetModuleFileNameW`, `CreateFileMappingW`, `VirtualAlloc`.
  - `dxgi.dll`: `CreateDXGIFactory1`, `CreateDXGIFactory2` *(static imports — Windows loads `bin\dxgi.dll` before `larp.exe` reaches `main`!)*.
  - `user32.dll`: `GetAsyncKeyState`, `GetRawInputData`, `RegisterRawInputDevices`, `MapVirtualKeyW`.
  - `xinput1_4.dll`: `XInputGetState`, `XInputSetState`.
  - `hid.dll`: `HidD_*`, `HidP_GetCaps`.
- **Mod loader implementation:** `.pdata` function **`0x000c71e0..0x000cc4d9`** (21,241 B), referencing source path `apps\larp\src\mods.rs` (file offset `0xb26c29` / `0xb27318`), with directory-entry filter predicate **`0x000d1b10..0x000d1ca9`** and filename dedup `HashSet` insert **`0x000e8930`**.

### 1.2 Which Folders Does It Scan, in What Order, and Which Extensions?

Disassembly of `0x000c9999..0x000ca640` in `larp.exe` v1.2.4 proves the exact algorithm:

1. **Environment opt-out (`0x000c9999..0x000c9a61`):** Reads `LARP_NO_MODS` (`0xb27dcc`). If the value has length 1 and equals `'1'` (`cmp rdx, 1` at `0x000c9a3d`; `cmp bl, 0x31` at `0x000c9a5c`), jumps straight to `0x000cb3fb`, skipping all mod folders.
2. **Three candidate folders in strict priority order (`0x000c9ab2..0x000c9e92`):**
   | Priority | Path Constructed | Disassembly Evidence (`larp.exe` v1.2.4) |
   |---:|---|---|
   | **1** | **`<LarpRoot>\mods`** (`exe.parent().parent().join("mods")`) | `0x000c9ab2` (`current_exe`), `0x000c9ae1` (`parent()` → `bin\`), `0x000c9af9` (`parent()` → `<LarpRoot>\`), `0x000c9b82` (`"mods"` at `0xb27dd8`) |
   | **2** | **`<LarpRoot>\bin\mods`** (`exe.parent().join("mods")`) | `0x000c9c19..0x000c9c5c` (uses first `parent()`, joins `"mods"` at `0xb27dd8`) |
   | **3** | **`%LOCALAPPDATA%\larp\mods`** | `0x000c9d10` (`"LOCALAPPDATA"` at `0xb279a0`), `0x000c9d8e` (`"larp"` at `0xb279ac`), `0x000c9e02` (`"mods"` at `0xb27dd8`) |
3. **File & extension filter (`0x000be0a0` → `0x000ea6f0` → `0x000d1b10..0x000d1ca9`):**
   - Rejects directories (`test r8b, 0x10; jne` at `0x000d1b7d`) and non-file reparse entries (`0x000d1b61..0x000d1b85`).
   - Checks the last 3 ASCII bytes after `'.'` (`cmp byte [rax+r8-4], 0x2e` at `0x000d1bc0`), case-folded to lowercase (`0x000d1c18..0x000d1ca2`):
     - **`.dll`** (`0x64` `'d'` at `0x000d1c30`, `0x6c` `'l'` at `0x000d1c47`, `0x6c` `'l'` at `0x000d1c62`)
     - **`.asi`** (`0x61` `'a'` at `0x000d1c28`, `0x73` `'s'` at `0x000d1c82`, `0x69` `'i'` at `0x000d1c9f`)
4. **Per-folder sorting & cross-folder deduplication:**
   - Each folder's matching files are sorted (`0x000ca5f1..0x000ca63c`, Rust `slice::sort` → lexicographical/alphabetical order).
   - Each filename is ASCII-lowercased (`0x000ca34a..0x000ca4f7`) and inserted into a SwissTable `HashSet<String>` (`0x000ca52b: call 0xe8930`). If a file with the same case-insensitive name was already queued from an earlier folder, the later duplicate is skipped (**`<LarpRoot>\mods` overrides `<LarpRoot>\bin\mods`, which overrides `%LOCALAPPDATA%\larp\mods`**).

### 1.3 When Does It Run (Before or After the Title Starts)?

**Strictly BEFORE the title is mapped, bound, rendered, or started.**

- **Call graph evidence (`larp.exe` v1.2.4):** The **only** caller of `0x000c71e0` (`mods`) is `0x0011fa66` inside `0x0011d720..0x001213a6` (`larp` startup driver):
  1. `0x0011fa0c: call 0xebef0` — pre-launch advisor checks (`LARP_NO_ADVISOR`, `advisor.nv_heap_*`, `advisor.ram_below_rated`).
  2. **`0x0011fa66: call 0xc71e0` — `larp::mods`: MFG unlocker, `mods\` directory scan + `LoadLibraryW`, and `winmm.dll` diagnostics.**
  3. `0x0011fad3: call 0xf23b0` — maps `game_scarlett_master.exe` (`mapped at ...`), binds HLE/host/title imports (`bound ...`), configures resolution/DLSS/FSR, creates the D3D12 device and swapchain, and jumps to the title entrypoint.
- **Live timestamp evidence (`E:\Gta 6 xbox\larp-gwh\logs\play.log`):**
  - Line 2 / Line 30 (`20:00:29.478Z`): `INFO larp::mods: winmm.dll ...`
  - Lines 3–15: `build`, `mapped at 0x7ffd45480000 (preferred 0x140000000)`, `title 7952987A`, `bound game_scarlett_master.exe`
  - Line 47–51 (`20:00:45.794Z`–`20:00:45.867Z`): `larp_gpu::host: host device: D3D12 device made` (**+16.4 s after `larp::mods`**)
  - Line 82 (`20:00:50.164Z`): `larp_gpu::host: swap chain: presenting to a window` (**+20.7 s after `larp::mods`**)
- **Startup order when BOTH `bin\dxgi.dll` and `mods\GotTwoApplesMP.dll` are present:**
  1. `t = 0.0 s`: `larp.exe` statically imports `dxgi.dll!CreateDXGIFactory1/2` → Windows loads `bin\dxgi.dll` and runs `dxgi.dll!DllMain` (`proxy/src/lib.rs:281`). Note `PROXY_BOOTED` does **not** run yet (it defers until `try_register_dx12_swapchain`, `:1455`).
  2. `t ≈ 0.1 s`: `larp::mods` (`0x000cac77`) calls `LoadLibraryW("...\mods\GotTwoApplesMP.dll")` → `GotTwoApplesMP.dll!DllMain` runs **before** `game_scarlett_master.exe` is mapped and **before** `dxgi.dll` boots!
  3. `t ≈ 1–2 s`: `larp` maps `game_scarlett_master.exe` and starts the title.
  4. `t ≈ 16–21 s`: `larp_gpu::host` calls `CreateDXGIFactory1/2` → `CreateSwapChainForHwnd` → `dxgi.dll` finally runs `boot_menyoo_proxy_once()` (`:962`) and spawns `menyoo-dx12-base-scan` (`:996`).

> **Critical Race Caught:** Because `GotTwoApplesMP.dll` loads ~20 s earlier than `dxgi.dll`'s `base-scan` thread, `GotTwoApplesMP.dll` will almost always find `game_scarlett_master.exe` and patch `main_tick_callsite` **first**! Today, `auto_detect_title_image_base()` (`src/lib.rs:330-348`) only recognizes the title PE base if `main_tick_callsite` still points to unmodified `main_tick_orig_target` — so without `hookhub` publishing `title_image_base`, `dxgi.dll` would fail base detection altogether!

### 1.4 Does LarpCity Call Any Export (Init Function / API Table)?

**No — pure `LoadLibraryW` only.**

Disassembly of the mod-loading loop at `0x000caaeb..0x000cb0f0` proves:
- `0x000cac77: call [kernel32.dll!LoadLibraryW]`
- `0x000cac7d: test rax, rax; je 0xcadb0`
- On success (`rax != 0`), `larp.exe` **never** stores `rax` and **never** calls `GetProcAddress`. It immediately frees the UTF-16 path buffer (`0x000cac93`), emits the `larp::mods` `INFO` tracing event (`0x000cac98..0x000caf40`), prints the stderr summary line (`0x000caf8d..0x000caff5`), and moves to the next file.
- Every mod loaded by `larp::mods` is initialized strictly through its PE entry point **`DllMain(hinst, DLL_PROCESS_ATTACH, reserved)`**. (Therefore `DllMain` must obey Windows loader-lock rules: save `hinst`, call `DisableThreadLibraryCalls`, and spawn a worker thread or defer heavy work — never call `LoadLibrary`, `VirtualQuery` loops, or wait on threads inside `DllMain`.)

### 1.5 Version Availability (v1.2.4 vs v1.3.0)

| LarpCity Version | Built-in `mods\` Loader? | Behavior on `.dll` vs `.asi` | Evidence |
|---|---|---|---|
| **v1.1.6 – v1.1.12** | **Yes** | Loads `.dll` + `.asi` via `LoadLibraryW` | String-checked `E:\Gta 6 xbox\larp-gwh\backup-v1.1.{6,8,9,11,12}\bin\larp.exe` (`mods.rs`, `LARP_NO_MODS`, `mod loaded` all present) |
| **v1.2.4** | **Yes** | Loads **both** `.dll` and `.asi` directly via `LoadLibraryW` in alphabetical order | Disassembled `E:\Gta 6 xbox\larp-gwh\bin\larp.exe` (`0x000c71e0`, `0x000d1b10`) |
| **v1.3.0** | **Yes** | Loads `.dll` directly via `LoadLibraryW`; **defers `.asi` files** beside `ViceHook.dll` to ViceHook to fix Issue #2740 | `github.com/larpcity/larp` Issue #2740 (*"Mods: larp also loads the .asi plugins beside ViceHook.dll (error 126, or the plugin runs twice)"*) + user v1.3.0 log quotes *(Unverified in local v1.3.0 binary — see §5.3)* |

### 1.6 Exact Log Line Format

From `tracing::Metadata` structs in `larp.exe` v1.2.4 (`.rdata` `0x00b28978` for `mods.rs:330` and `0x00b28a50` for `mods.rs:334`, level checks at `0x000cac9f` and `0x000cadd7`, and stderr format strings at `0x00b27e10..0x00b27e70`):

- **On load success (`mods.rs:330`, level `INFO`, fields `[message, mod_name, path]`):**
  - Tracing log (`play.log`):
    ```text
    2026-12-07T20:00:29.478265Z  INFO larp::mods: mod loaded mod_name=<stem> path=<full_path>
    ```
  - Stderr console line:
    ```text
    Mod <stem> loaded (<full_path>)
    ```
- **On load failure (`mods.rs:334`, level `WARN`, fields `[message, mod_name, path, error]`):**
  - Tracing log (`play.log`):
    ```text
    2026-12-07T20:00:29.478265Z  WARN larp::mods: mod failed to load mod_name=<stem> path=<full_path> error=<win32_err>
    ```
  - Stderr console line:
    ```text
    Mod <stem> did not load (Windows error <win32_err>): running without it.
    ```
- **v1.3.0 plugin-host deferral (from user-supplied v1.3.0 logs; exact tracing fields unverified in local binary):**
  ```text
  <stem> left to its plugin host ViceHook.dll (loads .asi files beside it)
  ```
- **Note on `mod_name`:** Extracted as the file stem (stripping the final `.dll`/`.asi` extension at `0x000cab60..0x000cabf8`), e.g. `GotTwoApplesMP` for `GotTwoApplesMP.dll`.

---

## 2. Under ViceHook (`.asi`) & Kerosene

### 2.1 Can a Rust `cdylib` Be Loaded as an `.asi`? What Entry / Exports Are Needed?

**Yes.** On Windows, an `.asi` plugin is an ordinary x64 PE DLL (`crate-type = ["cdylib"]`) with its file extension renamed from `.dll` to `.asi`.

- **Required exports for ViceHook (`github.com/0x000NULL/vicehook`, `github.com/ACDevkit/vicehook`):** **None.**
  - ViceHook enumerates `*.asi` beside `ViceHook.dll`, copies each file into `%TEMP%\ViceHook\` (so the original `.asi` isn't file-locked and can be hot-reloaded with `Insert`), and loads the copy via `LoadLibraryW`.
  - The **only** entry point ViceHook triggers is the standard PE `DllMain(hinst: HMODULE, reason: u32, reserved: *mut c_void) -> i32`.
- **Optional ViceHook SDK imports (if registering a fiber):**
  - C signatures from `0x000NULL/vicehook` (`sdk/inc/main.h`):
    ```rust
    type ScriptRegisterFn = unsafe extern "C" fn(module: *mut c_void, script_main: extern "C" fn());
    type ScriptUnregisterFn = unsafe extern "C" fn(module: *mut c_void);
    type ScriptWaitFn = unsafe extern "C" fn(ms: u32);
    ```
  - A Rust `cdylib` does **not** need to link `ViceHook.lib` statically; it could probe `GetModuleHandleA(b"ViceHook.dll\0")` + `GetProcAddress` dynamically so the same binary loads cleanly even without ViceHook.
- **Note on Kerosene's Addon API (`github.com/ACDevkit/Kerosene`, `docs/ADDONS.md`, `include/kerosene_addon.h`):**
  - Separate from ViceHook's `.asi` loader, Kerosene v0.10.0+ scans sibling `.asi` files for two C exports: `kerosene_addon_info(KeroseneAddonInfoV1* out) -> i32` and `kerosene_addon_init(const KeroseneApiV1* api) -> i32`, allowing plugins to register pages under Kerosene's *Addons* tab (with a 3-crash/30 s fault guard). This is strictly optional UI hosting — **not** required to run alongside Kerosene.

### 2.2 Is Calling Our Raw-RVA Game Functions From a ViceHook Script Fiber Safe?

**Partially safe in steady-state gameplay, but architecturally inferior and carries 5 concrete hazards compared to our `main_tick_callsite` hook.**

How ViceHook ticks (`github.com/0x000NULL/vicehook`):
- ViceHook scans `game_scarlett_master.exe`'s `.pdata` table for native handlers, detours **`PLAYER::PLAYER_PED_ID`** (invoked across ~100,000 call sites in game scripts), detects new frames when `GET_FRAME_COUNT` increments, and switches (`SwitchToFiber`) into each registered `.asi` fiber inside that active game `scrThread`.

**Five concrete risks of moving our raw-RVA MP tick into a ViceHook script fiber:**

1. **`scrThread` TLS contamination (`0x00A54D90`, `rage::scrThread::sm_CurrentThread`):**
   - Our raw-RVA functions (`src/hook.rs`, audited in `docs/research/vise/NOTES.md:117,180-183`) are deliberately **`scrThread`-free** (`ScriptResourceBlip` `0x029E97C0`/`0x029E9930`, `fn_create_ped_direct` `0x03B6A750`, `submit_vehicle_create` `0x04ABE250`, `ui_game_feed_post` `0x05A7A070`).
   - Inside a ViceHook fiber, `sm_CurrentThread` is **non-null** and points to whichever arbitrary game script happened to call `PLAYER_PED_ID()` first on that frame. Any engine helper that branches on `sm_CurrentThread != nullptr` (e.g., `PedLockComponent` freeze/collision locks, script-resource ownership tables, mission-entity cleanup hooks) can silently bind MP state to that transient script, causing blips/locks/entities to vanish when that script terminates. *(Unverified in-game which specific raw RVAs in our MP subset inspect non-null `sm_CurrentThread`; see §5.3.)*
2. **Ticks stall during pause, loading screens, and cutscenes:**
   - ViceHook's fiber only runs when a game script calls `PLAYER::PLAYER_PED_ID()` and `GET_FRAME_COUNT` advances. Pausing the game or entering a cutscene halts the fiber — stalling MP keepalives, peer despawn cleanup, and pause-safe UI/map updates. GotTwoApples already solves this with `pause_safe_tick_callsite` (`0x00b0bed4`, `config/rvas.json:474`).
3. **Fiber stack size & Rust TLS / unwind invariants:**
   - Windows fibers swap stack bounds (`TEB.StackBase`/`StackLimit`) while **sharing** the OS thread's TLS slots. Deep Rust stack frames + FFI calls into RAGE risk overflowing ViceHook's fiber stack. Rust `thread_local!` guards (like `IN_MAIN_TICK`, `src/hook.rs:9814`) must never be held across `WAIT(0)` yields, and unwinding across `SwitchToFiber` is UB (every fiber entry must use `catch_unwind`).
4. **No post-camera-update hook (`cam_update_callsite` `0x0a81960`):**
   - Script fibers execute *before* the camera system updates `g_RenderedCamFrame` (`cam_mat_base` `0xa02cf40`). Projecting 3D peer nametags from a script fiber introduces **1-frame camera lag/swimming** (`src/hook.rs:8365-8387` runs `coop::should_draw_nametags()` right after `cam_update_callsite` specifically to prevent this).
5. **Hard ViceHook dependency, v1.2.4 double-load, and `%TEMP%\ViceHook` path breakage:**
   - Requiring ViceHook breaks the standalone requirement.
   - Shipping an `.asi` in `mods\` alongside `ViceHook.dll` triggers **`larpcity/larp#2740`** on LarpCity v1.2.4: because `GotTwoApplesMP.asi` sorts before `ViceHook.dll`, `larp::mods` loads it directly (succeeding if it doesn't statically import `ViceHook.dll`!), and then `ViceHook.dll` copies it to `%TEMP%\ViceHook\` and loads a **second instance** in the same process!
   - Even on v1.3.0, ViceHook's `%TEMP%\ViceHook\` copy breaks `GetModuleFileNameW(hmod)`-relative config lookup (`GotTwoApples/` or `rvas.json`).

### 2.3 Coexistence With ViceHook + Kerosene (Zero Hook Conflicts!)

| Hook Surface | GotTwoApples / `GotTwoApplesMP.dll` | ViceHook (`0x000NULL/vicehook`) + Kerosene | Conflict? |
|---|---|---|---|
| **Game tick** | `E8` callsites `0x0b0c9bd` (main), `0x00b0bed4` (pause-safe), `0x0a81960` (cam) | Detours `PLAYER::PLAYER_PED_ID` native handler | **None** |
| **Overlay / Present** | `IDXGISwapChain3::Present` / `Present1` vtable (DX12) | Separate click-through **Direct2D layered window** (does NOT hook DXGI `Present`) | **None** *(Verify visually that Z-order with borderless window behaves well — §5.3)* |
| **Mod loader (`mods\`)** | `GotTwoApplesMP.dll` (`.dll`, loaded once by `larp::mods`) | `ViceHook.dll` (loaded by `larp::mods`) loads `Kerosene.asi` (`.asi`) | **None** (`.dll` is ignored by ViceHook's `*.asi` scan!) |

---

## 3. Hook-Sharing Design: `crates/gottwoapples-hookhub`

### 3.1 Discovery Mechanism: Named Pagefile Mapping vs. Exported Registry

| Criterion | Option A: Exported Registry (`EnumProcessModules` + `GetProcAddress`) | Option B: Per-Process Named File Mapping (`CreateFileMappingW`) — **Recommended** |
|---|---|---|
| **Concurrent init race** | **Racy:** two DLLs calling `EnumProcessModules` concurrently can both miss each other and double-patch the callsite. | **Race-free:** `CreateMutexW("Local\\GotTwoApples_HookHub_Init_<pid>")` + atomic `CreateFileMappingW("Local\\GotTwoApples_HookHub_v1_<pid>")` (`ERROR_ALREADY_EXISTS`). |
| **Filename independence** | Must scan *all* loaded modules because the first DLL could be `dxgi.dll`, `GotTwoApplesMP.dll`, or a `%TEMP%\ViceHook\` copy. | O(1) kernel lookup by PID; completely agnostic to DLL names and paths. |
| **Unload safety of hub state** | **Hazard:** hub struct lives in DLL A's `.data` section — if DLL A calls `FreeLibrary`, DLL B dereferences unmapped memory. | **Safe:** Windows kernel ref-counts the 4 KiB pagefile section until the **last** DLL unmaps and closes its handle. |
| **Multi-instance isolation** | Process-local. | Process-local (`_<pid>` suffix prevents collisions between two game instances). |
| **Complexity** | Medium (module walk + PE export checks + separate mutex). | Low (~80 LOC using `windows-sys`, zero external deps). |

**Choice:** **Option B** — per-process named pagefile-backed mapping (`INVALID_HANDLE_VALUE`, 4 KiB `PAGE_READWRITE`) named `Local\GotTwoApples_HookHub_v1_<pid>`, guarded during one-time init and registration mutations by `Local\GotTwoApples_HookHub_Init_<pid>` (a named Win32 mutex).

### 3.2 Versioning, Layout & `title_image_base` Sharing

The single 4 KiB `#[repr(C)]` `HubShared` page starts with a self-describing header:
- `magic: u64` = `0x4732_4148_5542_3031` (`"G2AHUB01"`)
- `abi_major: u32` = `1` (also encoded in the object name `_v1_<pid>`, so incompatible major versions live in disjoint mappings and can never misinterpret each other's layout)
- `abi_minor: u32` = `0` (strictly append-only fields inside the 4 KiB page; readers check `abi_minor >= N` before touching newer fields)
- `struct_size: u32` = `size_of::<HubShared>() as u32`
- `init_state: AtomicU32` (`0` = fresh zero-filled page, `1` = initializing, `2` = ready)
- **`title_image_base: AtomicU64`** — solves the §1.3 startup-order bug: whichever DLL locates `game_scarlett_master.exe` first publishes its base here so later DLLs (`dxgi.dll`) read `hub.title_base()` in O(1) instead of failing `auto_detect_title_image_base()` on an already-patched `main_tick_callsite`!
- **Three `CallsiteHub` tables** (`MainTick`, `PauseSafeTick`, `CamUpdate`), each holding `callsite_addr`, `orig_target`, `chained_target`, `stub_mem`, `installed: AtomicU32`, and `slots: [CallbackSlot; 16]`.
- **One `PresentHub` table** holding `host_claimed: AtomicU32`, `host_is_dxgi_proxy: AtomicU32`, `active_swapchain: AtomicUsize`, `active_hwnd: AtomicUsize`, `slots: [PresentSlot; 8]`.
- **One `InputHub` table** holding `iat_installed: AtomicU32`, `wndproc_installed: AtomicU32`, `larp_hold_mask: AtomicU64` (1 bit per registered DLL), and `slots: [InputFilterSlot; 8]`.

### 3.3 Callsite Hook Architecture: Ordering & True Unload Safety

Today `src/hook.rs:8279-8303` (`write_stub`) emits a 33-byte RWX stub in `alloc_near(callsite)` (`±2 GiB`) that calls `orig_target` and one hardcoded Rust `callback`.

In `hookhub`, all three shared callsites (`main_tick_callsite` `0x0b0c9bd`, `pause_safe_tick_callsite` `0x00b0bed4`, `cam_update_callsite` `0x0a81960`) are 0-arg `void ()` `CALL rel32` sites. Instead of pointing the `VirtualAlloc` stub into DLL A's code segment (which would crash if DLL A unloaded), `hookhub` emits a **~112-byte position-independent x64 dispatcher directly into the `VirtualAlloc` near-page**:

```asm
; Process-owned VirtualAlloc near-stub (NEVER lives inside any DLL image!)
; Layout of each 32-byte CallbackSlot in HubShared:
;   +0x00 fn_ptr:    AtomicUsize  (0 = empty)
;   +0x08 user_data: AtomicUsize
;   +0x10 in_flight: AtomicU32
;   +0x14 priority:  i32
;   +0x18 active:    AtomicU32    (1 = enabled, 0 = draining/disabled)
push rbx
push rsi
sub  rsp, 0x28              ; 16-byte Win64 stack alignment + 32-byte shadow space
mov  rax, <chained_target>  ; orig_target (or foreign E8 target if chaining!)
call rax
mov  rbx, <slots_base_ptr>  ; &HubShared.callsites[kind].slots[0]
mov  esi, 16                ; MAX_CALLSITE_SLOTS
.loop:
mov  eax, dword ptr [rbx + 0x18] ; active?
test eax, eax
jz   .next
lock inc dword ptr [rbx + 0x10]  ; in_flight++
mov  rax, qword ptr [rbx + 0x00] ; reload fn_ptr after incrementing in_flight!
test rax, rax
jz   .dec_only
mov  rcx, qword ptr [rbx + 0x08] ; arg0 = user_data
call rax
.dec_only:
lock dec dword ptr [rbx + 0x10]  ; in_flight--
.next:
add  rbx, 32
dec  esi
jnz  .loop
add  rsp, 0x28
pop  rsi
pop  rbx
ret
```

**Why this design is bulletproof:**
- **Zero-crash unload for ANY DLL (including the first installer):**
  1. The executable stub resides in process-owned `VirtualAlloc` memory (never `VirtualFree`'d while the process runs) and reads `HubShared` (kernel-refcounted while any DLL is mapped; note: the first installer also leaks/pins one mapping view handle or pins the hub mapping with `DuplicateHandle` so the `HubShared` page itself stays mapped even if every DLL unloads!).
  2. When a DLL unregisters a callback (outside `DllMain` / not on the tick thread): under the hub mutex it sets `active = 0`, stores `fn_ptr = 0` (`Release`), and spins with `yield_now()` until `in_flight.load(Acquire) == 0` (bounded, typically `<1 ms`, never deadlocks if called from the tick thread itself because we check `in_flight == 0` only when `GetCurrentThreadId() != tick_tid`).
  3. On `DLL_PROCESS_DETACH` with `reserved != null` (process terminating), skip waiting and return immediately — matching `proxy/src/lib.rs:288-292`.
- **Deterministic priority ordering:** Under the hub mutex, `register_callsite` inserts the new callback and keeps the active slice sorted by ascending `priority: i32` (with a seqlock/double-check or fixed priority-bucketed slot assignment so registration never moves an `in_flight` slot — specifically, **4 priority buckets × 4 slots = 16 slots**, so inserting into a bucket NEVER shifts another DLL's active slot!).
  - **Recommended priorities:**
    - `MainTick`: `PRIORITY_TRAINER = 100` (GotTwoApples menu), `PRIORITY_MP = 200` (`GotTwoApplesMP.dll`).
    - `PauseSafeTick`: `PRIORITY_TRAINER = 100`, `PRIORITY_MP = 200`.
    - `CamUpdate`: `PRIORITY_CAM_OVERRIDE = 100` (GotTwoApples First-Person / FreeCam / FOV writes `cam_mat_base` **first**), `PRIORITY_MP_NAMETAGS = 200` (`GotTwoApplesMP.dll` projects 3D peer nametags using the **already-overridden** camera matrix — zero 1-frame lag!).

### 3.4 DXGI `Present` / `ResizeBuffers` Sharing Architecture

Unlike 0-arg callsites, DXGI `Present` involves COM state (`ID3D12Device`, `ID3D12CommandQueue`, `NUM_ALLOCS = 4` command allocators, `ID3D12GraphicsCommandList`, `ID3D12Fence`, Streamline unwrap, and `ResizeBuffers` GPU drain).

1. **Race-free Present host election:**
   - **Case A — Our `bin\dxgi.dll` proxy is loaded:** Remember `larp.exe` statically imports `dxgi.dll`, so `dxgi.dll` is ALREADY mapped before `larp::mods` runs `GotTwoApplesMP.dll!DllMain`. `hookhub` checks:
     ```rust
     let h = GetModuleHandleA(b"dxgi.dll\0".as_ptr());
     let our_proxy = !h.is_null() && GetProcAddress(h, b"MenyooDX12ProxyMarker\0".as_ptr()).is_some();
     ```
     (`MenyooDX12ProxyMarker` already exists at `proxy/src/lib.rs:94-97`!). If `our_proxy == true`, `GotTwoApplesMP.dll` does **not** touch DXGI — it simply registers its `PresentCallbacks` in `HubShared` and lets `dxgi.dll` host `Present`/`ResizeBuffers`.
   - **Case B — Standalone `GotTwoApplesMP.dll` (or third-party `dxgi.dll` like ReShade / OptiScaler):** `our_proxy == false`. Under the hub mutex, `hookhub` claims `present.host_claimed` (`0 -> 1`), pins its own DLL with `GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN, ...)` so the vtable target can never become dangling, and installs the Present host via:
     1. **Primary (early-load path, works under `larp::mods`):** Patch `larp.exe`'s PE32+ IAT slots for `dxgi.dll!CreateDXGIFactory1` and `dxgi.dll!CreateDXGIFactory2` (reusing the exact PE32+ IAT walker proven in `proxy/src/lib.rs:2632-2762`!). Because `larp::mods` runs ~16–20 s *before* `larp_gpu::host` creates its factory, this intercepts the real `IDXGIFactory` → `CreateSwapChain*` → `ID3D12CommandQueue` + `ID3D12Device` + `IDXGISwapChain3` + `HWND` identically to `bin\dxgi.dll` (including Streamline unwrap and chaining cleanly over ReShade/OptiScaler!).
     2. **Fallback (late injection after swapchain already exists):** If no swapchain is captured within e.g. 25 s (or if `larp_gpu::host` already created it before load), create a temporary hidden message-only `HWND`, dummy `D3D12CreateDevice` + `CreateCommandQueue` + `CreateSwapChainForHwnd`, read the live `IDXGISwapChain3` vtable slots (`8`/`13`/`22`/`39`) + `ID3D12CommandQueue::ExecuteCommandLists` slot (`10`) to capture the live `Direct` command queue on the first Present, then destroy the dummy objects.
2. **Single-submission 0.00 ms fast path:**
   - Each subscriber slot stores an atomic `wants_draw: *const AtomicBool` (or fast `wants_draw_fn`), `priority: i32`, `record_fn`, and `on_resize_fn`.
   - On every `Present` / `Present1` (skipping `DXGI_PRESENT_TEST_FLAG` `0x1` and re-entrancy `IN_PRESENT`):
     1. Notify `on_present_frame` counters (lock-free).
     2. Check if **any** active subscriber has `wants_draw == true`. If **none** do, return immediately (**0.00 ms, ZERO mutex locks, ZERO `ExecuteCommandLists` / `Signal`**, preserving Smooth Motion / DLSS-FG / FSR3-FG just like `proxy/src/lib.rs:1648-1652`!).
     3. If ≥1 subscriber wants to draw: acquire the **single** `SwapChainOverlayCtx`, wait on `alloc_fence[slot]`, reset `allocs[slot]` & `cmd_list`, emit **one** `PRESENT -> RENDER_TARGET` barrier, invoke each active subscriber's `record_fn(&ctx, user_data)` in ascending priority order (`PRIORITY_POSTFX = 100`, `PRIORITY_MENU = 200`, `PRIORITY_MP_HUD = 300`, `PRIORITY_TOASTS = 400`), emit **one** `RENDER_TARGET -> PRESENT` barrier, and execute **one** `ExecuteCommandLists` + `Signal`!
   - On `ResizeBuffers` / `ResizeBuffers1`: call `drain_swapchain_before_resize` (`wait_idle`) and notify every subscriber's `on_resize_fn` so each DLL releases any swapchain-sized cached resources before the host resizes.

### 3.5 What If ViceHook or Another Mod Patches the Same Callsite or Vtable?

- **ViceHook (`0x000NULL/vicehook` / `ACDevkit/vicehook`):** Zero overlap on both callsites (`PLAYER_PED_ID` detour) and Present (D2D layered window).
- **Another mod patches `main_tick_callsite` (`0x0b0c9bd`) BEFORE us:**
  - **Base detection:** Do **not** rely solely on `actual_target == main_tick_orig_target` (`src/lib.rs:347`). Instead, validate `game_scarlett_master.exe` via an immutable PE fingerprint (`TimeDateStamp == 0x6AF783D4` + `SizeOfImage == 0x0B06D000` for 1.0.2.1, or a secondary read-only code byte pattern near `main_tick_callsite`) and check `hub.title_base()` first.
  - **Callsite opcode == `0xE8` (`CALL rel32`) targeting `foreign_target != expected_target`:**
    - Check if `foreign_target == hub.callsites[kind].stub_mem` → already ours, simply register callback!
    - Otherwise, verify `foreign_target` lies in committed executable memory (`VirtualQuery` with `PAGE_EXECUTE*`), log a clear `WARN` (`"HookHub: chaining over foreign E8 hook at 0x{:X} -> 0x{:X}"`), and emit our `VirtualAlloc` stub calling `foreign_target` instead of `expected_target`! Both the foreign mod and all our DLLs now execute cleanly every frame.
  - **Callsite opcode == `0xE9` (JMP detour) or `0xFF 0x25` (indirect JMP):** Unsafe to overwrite a mid-detour instruction; return `Err(HubError::ForeignInlineDetour(opcode))` and log diagnostics (caller can fall back to `pause_safe_tick_callsite` if needed).
- **Another mod patches `IDXGISwapChain::Present` vtable (ReShade, Special K, Streamline, FSR3, RTSS, Steam/Discord):**
  - Vtable hooking composes by chaining: if they hooked before us, `patch_vtable_slot` (`proxy/src/lib.rs:458-487`) saves their hook as `orig`; if they hook after us, they save our `hooked_present` as their `orig`. Our existing Streamline unwrapper (`try_unwrap_streamline_raw`, `:875-894`) and multi-vtable patching (`sc_raw`, `IDXGISwapChain1`, `IDXGISwapChain3`, `:1516-1570`) carry over directly into `hookhub`'s Present host.

### 3.6 Concrete Rust API Signatures (`crates/gottwoapples-hookhub`)

```rust
#![cfg(all(windows, target_arch = "x86_64"))]

use std::ffi::c_void;
use std::sync::atomic::AtomicBool;

pub const HUB_ABI_MAJOR: u32 = 1;
pub const HUB_ABI_MINOR: u32 = 0;

/// Callsite dispatch priorities (lower runs first; bucketed into 4 tiers: 0..99, 100..199, 200..299, 300+).
pub const PRIORITY_FIRST: i32 = 50;
pub const PRIORITY_TRAINER: i32 = 100;      // Menu tick & camera override (writes cam_mat_base first)
pub const PRIORITY_MP: i32 = 200;           // GotTwoApplesMP tick & 3D nametags (reads updated cam_mat_base)

/// Present compositing priorities (lower records earlier onto the shared ID3D12GraphicsCommandList).
pub const PRESENT_PRIORITY_POSTFX: i32 = 100;
pub const PRESENT_PRIORITY_MENU: i32 = 200;
pub const PRESENT_PRIORITY_MP_HUD: i32 = 300;
pub const PRESENT_PRIORITY_TOASTS: i32 = 400;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallsiteKind {
    MainTick = 0,
    PauseSafeTick = 1,
    CamUpdate = 2,
}

#[derive(Clone, Copy, Debug)]
pub struct CallsiteSpec {
    pub kind: CallsiteKind,
    pub callsite_addr: usize,
    pub expected_orig_target: usize,
    /// Allow chaining if an external mod already patched `E8 rel32` to committed RX/RWX memory.
    pub allow_foreign_e8_chain: bool,
}

pub type TickCallback = unsafe extern "system" fn(user_data: usize);

/// C-ABI frame context passed to every Present subscriber while `backbuffer` is in
/// `D3D12_RESOURCE_STATE_RENDER_TARGET` on the host's single shared `ID3D12GraphicsCommandList`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PresentFrameCtx {
    pub struct_size: u32,
    pub width: u32,
    pub height: u32,
    pub dxgi_format: u32,           // Normalized RTV DXGI_FORMAT
    pub backbuffer_index: u32,
    pub _pad: u32,
    pub device: *mut c_void,        // Borrowed ID3D12Device* (do NOT Release)
    pub queue: *mut c_void,         // Borrowed ID3D12CommandQueue* (DIRECT)
    pub cmd_list: *mut c_void,      // Borrowed ID3D12GraphicsCommandList* (open, RT state)
    pub backbuffer: *mut c_void,    // Borrowed ID3D12Resource* (RENDER_TARGET state)
    pub swapchain: *mut c_void,     // Borrowed IDXGISwapChain3*
    pub hwnd: *mut c_void,          // HWND
}

/// Returns non-zero (`1`) if this callback recorded draw commands onto `ctx.cmd_list`.
pub type PresentRecordFn = unsafe extern "system" fn(ctx: *const PresentFrameCtx, user_data: usize) -> u8;
pub type PresentNotifyFn = unsafe extern "system" fn(user_data: usize);
pub type ResizeNotifyFn = unsafe extern "system" fn(swapchain: *mut c_void, user_data: usize);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PresentCallbacks {
    pub priority: i32,
    /// Lock-free flag polled on every Present; if NULL, `record` is called unconditionally.
    pub wants_draw: *const AtomicBool,
    /// Optional lightweight per-Present counter tick (called even when `wants_draw` is false).
    pub on_frame: Option<PresentNotifyFn>,
    pub record: PresentRecordFn,
    pub on_resize: Option<ResizeNotifyFn>,
    pub user_data: usize,
}

/// Lock-free input suppression state published by each DLL into `InputHub`.
#[repr(C)]
pub struct InputSuppressState {
    pub block_arrows: AtomicBool,
    pub block_open_vk: u32,          // 0 = none
    pub block_full_keyboard: AtomicBool, // Modal text prompt / IP entry
    pub block_mouse_wheel: AtomicBool,
    pub hold_larp_pad: AtomicBool,   // Requests LARP_TRAINER=1 pad hold (0x5A52_4F58_0000)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubError {
    MappingCreateFailed(u32),
    AbiMismatch { found_major: u32, expected_major: u32 },
    InvalidCallsiteOpcode(u8),
    ForeignInlineDetour(u8),
    NearStubAllocFailed,
    VirtualProtectFailed(u32),
    SlotsFull,
}

/// Process-local handle to the shared `HubShared` mapping. Cheap to hold in a `OnceLock`.
pub struct HookHub { /* mapping HANDLE, mutex HANDLE, *mut HubShared */ }

/// RAII tokens: `Drop` unregisters the callback and waits for `in_flight == 0`
/// (skipped automatically if `unregister_fast_on_process_exit()` is called during process teardown).
pub struct TickToken { /* ... */ }
pub struct PresentToken { /* ... */ }
pub struct InputToken { /* ... */ }

impl HookHub {
    /// Opens or atomically creates `Local\GotTwoApples_HookHub_v1_<pid>`. Safe outside `DllMain`.
    pub fn attach_or_create() -> Result<&'static Self, HubError>;

    /// Publishes or queries the discovered `game_scarlett_master.exe` PE base across all our DLLs.
    pub fn title_base(&self) -> Option<u64>;
    pub fn publish_title_base(&self, base: u64) -> u64;

    /// Installs the near-stub callsite hook if not yet installed, and registers `cb` at `priority`.
    pub fn register_callsite(
        &self,
        spec: CallsiteSpec,
        priority: i32,
        cb: TickCallback,
        user_data: usize,
    ) -> Result<TickToken, HubError>;

    /// Claims the DXGI Present host role (called by `bin\dxgi.dll`, or by standalone MP via
    /// `larp.exe` DXGI IAT hook when `MenyooDX12ProxyMarker` is absent). Returns `true` if caller won.
    pub fn claim_present_host(&self, is_dxgi_proxy: bool) -> bool;

    /// Returns true if `bin\dxgi.dll` (our proxy) is already loaded in this process.
    pub fn our_dxgi_proxy_present() -> bool;

    /// Registers a DX12 Present overlay/PostFX subscriber.
    pub fn register_present(&self, cbs: PresentCallbacks) -> Result<PresentToken, HubError>;

    /// Called by the Present host inside `composite_on_swapchain` / `drain_swapchain_before_resize`.
    pub fn any_present_wants_draw(&self) -> bool;
    pub fn notify_present_frame(&self);
    pub unsafe fn dispatch_present(&self, ctx: &PresentFrameCtx) -> bool;
    pub unsafe fn dispatch_resize(&self, swapchain: *mut c_void);

    /// Registers a DLL's input-suppression state & installs shared host IAT/WndProc/larp_hold hooks once.
    pub fn register_input_filter(
        &self,
        state: &'static InputSuppressState,
    ) -> Result<InputToken, HubError>;

    /// Drives `LARP_TRAINER=1` (`0x5A52_4F58_0000`) from the union of all registered `hold_larp_pad` flags.
    pub fn tick_shared_larp_hold(&self, now_ms: u64);
}
```

### 3.7 Exact Changes Needed in Our Existing Menu (`menyoo-dx12`) to Adopt `hookhub`

No code is changed in this spike; when we implement `crates/gottwoapples-hookhub`, the exact touch points in our existing menu are:

1. **`Cargo.toml` & `proxy/Cargo.toml`:** Add `crates/gottwoapples-hookhub` to workspace `members` and as a dependency of both `menyoo-dx12` and `menyoo-dx12-proxy`.
2. **`src/lib.rs:330-348` (`auto_detect_title_image_base`) & `:1743-1773` (`set_title_image_base`):**
   - At the top of `auto_detect_title_image_base()`, check `if let Some(b) = hub.title_base() { return Some(b as usize); }`.
   - Extend `matches_base(base)` so it accepts either an unmodified `E8 -> main_tick_orig_target` OR a valid PE header fingerprint (`TimeDateStamp`/`SizeOfImage`) when `hub` has already patched `main_tick_callsite` (or a foreign `E8` hook is present).
   - Inside `set_title_image_base(base)`, call `hub.publish_title_base(base as u64)` before `hook::install`.
3. **`src/hook.rs:8306-8360` (`install`), `:8738-8797` (`install_pause_safe_hook`), `:8799-8860` (`install_cam_fov_hook`), `:9252-9301` (`install_raw_callsite`), `:9304-9661` (`uninstall`):**
   - Replace `install_raw_callsite` (`:8332-8340`) with `hub.register_callsite(CallsiteSpec { kind: CallsiteKind::MainTick, callsite_addr, expected_orig_target, allow_foreign_e8_chain: true }, PRIORITY_TRAINER, menyoo_main_tick_trampoline_hub, 0)`. Store the returned `TickToken` inside `ActiveHook` (removing raw `orig_rel32` / `stub_mem` restoration from `uninstall()` `:9650-9659` so unloading the menu never unpatches `main_tick_callsite` out from under `GotTwoApplesMP.dll`!).
   - Do the same for `install_pause_safe_hook` (`:8738`, `CallsiteKind::PauseSafeTick`, `PRIORITY_TRAINER`) and `install_cam_fov_hook` (`:8799`, `CallsiteKind::CamUpdate`, `PRIORITY_CAM_OVERRIDE = 100`).
   - Add a 3-line wrapper `unsafe extern "system" fn menyoo_main_tick_trampoline_hub(_user_data: usize) { menyoo_main_tick_trampoline(); }` (same for pause-safe and cam-update).
   - Trainer-only hooks that MP does not share (`install_skin_mtx_hook` `:9173`, `rainbomizer`, `ped_factory`, `appearance_swap`) stay private in `src/hook.rs` untouched.
4. **`proxy/src/lib.rs:962-1044` (`boot_menyoo_proxy_once`), `:1513-1570` (`try_register_dx12_swapchain`), `:1638-1776` (`composite_on_swapchain`), `:1881-1888` (`drain_swapchain_before_resize`):**
   - In `boot_menyoo_proxy_once()`: attach to `HookHub`, call `hub.claim_present_host(true)`, and register GotTwoApples's PostFX (`PRESENT_PRIORITY_POSTFX`) and Overlay (`PRESENT_PRIORITY_MENU`) callbacks plus its `InputSuppressState`.
   - In `composite_on_swapchain` (`:1638-1776`):
     - Call `hub.notify_present_frame()`.
     - Replace `:1650` (`if !want_postfx && !want_overlay && !want_fps`) with `if !hub.any_present_wants_draw() && !want_fps { return; }` — preserving the 0.00 ms zero-submit fast path!
     - Replace `:1756-1763` (direct `record_present_postfx` / `record_present_overlay` calls) with `let drew = unsafe { hub.dispatch_present(&frame_ctx) };` inside the existing single `PRESENT -> RENDER_TARGET -> ... -> PRESENT` barrier and single `ExecuteCommandLists` + `Signal` (`:1753-1775`).
   - In `drain_swapchain_before_resize` (`:1881-1888`): after `ctx.wait_idle()`, call `unsafe { hub.dispatch_resize(sc_raw) }`.
5. **`proxy/src/lib.rs:1959-2014` (`install_wheel_subclass`), `:2612-2762` (`install_host_input_iat_hooks`), & `src/larp_hold.rs`:**
   - Delegate IAT hook installation, `GWLP_WNDPROC` suppression checks, and `0x5A52_4F58_0000` `larp_hold` updates to `hookhub` so standalone `GotTwoApplesMP.dll` and co-loaded `dxgi.dll` share one set of input hooks and OR their suppression/hold flags cleanly (detailed in §4).

---

## 4. Input When Our Menu (`dxgi.dll`) Is NOT Loaded

### 4.1 Reading Keyboard & Gamepad (Zero Dependency on `dxgi.dll`)

A key architectural fact from auditing the codebase: **`proxy/src/lib.rs:2437-2536`'s IAT hooks do NOT read input for the menu — they only *suppress* host reads from leaking into the game!**

GotTwoApples's actual input readers live in `src/lib.rs` (not `proxy/`) and explicitly **bypass** host IAT hooks:
- **Keyboard (`src/lib.rs:741-758, 803-810, 1408-1425`):** Resolves the unhooked `user32.dll!GetAsyncKeyState` via `GetProcAddress`, gated on `GetForegroundWindow()` belonging to `std::process::id()`.
- **Xbox / XInput pads (`src/lib.rs:836-872, 1234-1291`):** Resolves unhooked `XInputGetState` from `xinput1_4.dll` / `xinput9_1_0.dll` / `xinput1_3.dll` via `GetProcAddress` (125 Hz when connected, 1 Hz backoff when disconnected).
- **PlayStation DualSense / DS4 & generic HID pads (`src/lib.rs:962-1172`):** Calls `winmm.dll!joyGetPosEx` + `joyGetDevCapsW` (125 Hz connected / 1 Hz backoff, USB + Bluetooth).
- **Bonus LarpCity unified pad feed (`src/larp_hold.rs:18-37`):** When `LARP_TRAINER=1` is set, `larp.exe` publishes the live host controller button bitmask (DualSense + Xbox unified into GameInput bit layout) directly in `Page::buttons` at `0x5A52_4F58_0000`!

**Therefore, standalone `GotTwoApplesMP.dll` can read keyboard and both Xbox & DualSense gamepads with zero `dxgi.dll` involvement** (using a lightweight 60–120 Hz input poller or polling inside its HUD/tick loop with the exact same `GetProcAddress` readers).

### 4.2 Suppressing Input From Leaking Into the Game (Standalone vs. Co-Loaded)

When the minimal MP menu or server-address/nickname text prompt is open (see companion spike S2, `s2-ui-text-input.md`), keys and pad buttons must not trigger GTA VI gameplay actions.

1. **What `larp.exe` actually imports (verified in `larp.exe` v1.2.4 IAT):**
   - `user32.dll`: `GetAsyncKeyState`, `GetRawInputData` *(no `GetKeyState`/`GetKeyboardState`)*
   - `xinput1_4.dll`: `XInputGetState`
   - `hid.dll`: `HidP_GetCaps` only *(Larp reads DualSense HID reports directly via `ReadFile`, which is why `src/larp_hold.rs:4-10` explains that `dxgi.dll`'s XInput/HID IAT hooks do not stop Larp's controller thread!)*.
2. **Keyboard & RawInput suppression via `hookhub`:**
   - Moving the PE32+ host-IAT patcher (`proxy/src/lib.rs:2612-2762`, patching `user32!GetAsyncKeyState`, `GetKeyState`, `GetKeyboardState`, `GetRawInputData`, `xinput*!XInputGetState`, `hid!HidP_*`) and `GWLP_WNDPROC` subclass (`proxy/src/lib.rs:1959-2014`) into `hookhub` means:
     - **Standalone MP:** `GotTwoApplesMP.dll` initializes `hookhub`'s input hooks itself (using the swapchain `HWND` or `EnumWindows` for `GetCurrentProcessId()`), gaining full keyboard/arrow/text-prompt isolation without `dxgi.dll`.
     - **Menu + MP together:** Only one set of IAT/WndProc hooks is installed; each hook checks the **OR** of all registered `InputSuppressState` structs in `HubShared` (lock-free, ~1 ns).
3. **Controller suppression under LarpCity (`LARP_TRAINER=1`, `0x5A52_4F58_0000`):**
   - **Multi-DLL conflict if unshared:** In `src/larp_hold.rs:154-164`, a single DLL writes `page.menu_open.store(0)` whenever *its* menu closes. If both Menu and MP run independent copies of `larp_hold.rs`, the closed DLL will immediately overwrite `menu_open = 0` while the other DLL's menu is open!
   - **Fix via `hookhub`:** `hookhub::tick_shared_larp_hold(now_ms)` computes `want = any(slot.hold_larp_pad)` across all registered DLLs and drives the single `0x5A52_4F58_0000` state machine + 1500 ms post-close release latch (`src/larp_hold.rs:26, 122-141`).
   - **Standalone install caveat:** Stock LarpCity's `bin\launch.ps1` clears `env:LARP_*` (`launch.ps1:39`) and does **not** set `LARP_TRAINER=1` unless added (`docs/INSTALL.md:13`). Without `LARP_TRAINER=1`, keyboard MP navigation and typing suppression still work 100% cleanly via `hookhub`'s `user32` IAT + `WndProc` hooks, while DualSense/Xbox pad button suppression in LarpCity requires `$env:LARP_TRAINER = '1'` in `launch.ps1` (so the MP installer should add it just like our menu installer does).

---

## 5. Recommendation, Risks & Verification Plan

### 5.1 Recommended Load Path(s)

| Deployment Scenario | Load Path | Tick Source | Present / Overlay Host | Input Isolation |
|---|---|---|---|---|
| **Standalone MP** *(Primary)* | `<LarpRoot>\mods\GotTwoApplesMP.dll` (LarpCity `larp::mods` v1.2.4 & v1.3.0) | `hookhub` → `main_tick` (`0x0b0c9bd`), `pause_safe` (`0x00b0bed4`), `cam_update` (`0x0a81960`) | `hookhub` IAT hook on `larp.exe!CreateDXGIFactory1/2` (dummy-swapchain fallback) | `hookhub` IAT + `WndProc` + `larp_hold` |
| **MP + GotTwoApples Menu** *(Primary)* | `bin\dxgi.dll` + `<LarpRoot>\mods\GotTwoApplesMP.dll` | `hookhub` shared callsites (`PRIORITY_TRAINER` then `PRIORITY_MP`; `PRIORITY_CAM_OVERRIDE` then `PRIORITY_MP_NAMETAGS`) | `bin\dxgi.dll` (detected via `MenyooDX12ProxyMarker`); single shared DX12 submit | `hookhub` shared OR-mask + shared `larp_hold` |
| **MP + ViceHook + Kerosene** *(Primary)* | `<LarpRoot>\mods\GotTwoApplesMP.dll` beside `mods\ViceHook.dll` + `mods\Kerosene.asi` | `hookhub` shared callsites (zero conflict with ViceHook's `PLAYER_PED_ID` detour) | `hookhub` DXGI Present host (zero conflict with ViceHook's D2D layered window) | `hookhub` IAT + `WndProc` + `larp_hold` *(verify Kerosene keybind non-overlap, e.g. default open keys)* |
| **MP + ReShade / OptiScaler** *(Supported)* | Third-party `bin\dxgi.dll` + `<LarpRoot>\mods\GotTwoApplesMP.dll` | `hookhub` shared callsites | `hookhub` IAT hook on `larp.exe!CreateDXGIFactory1/2` chains cleanly over third-party `dxgi.dll` | `hookhub` IAT + `WndProc` + `larp_hold` |
| **`.asi` under ViceHook** *(Not recommended)* | — | Avoid: v1.2.4 double-load (`#2740`), `%TEMP%\ViceHook\` copy, `scrThread` TLS & pause-stall risks | — | — |

**Summary recommendation:**
- Support **one** clean, universal binary: **`GotTwoApplesMP.dll`** placed in **`<LarpRoot>\mods\`** (also works automatically in `<LarpRoot>\bin\mods\` and `%LOCALAPPDATA%\larp\mods\`).
- Do **not** ship an `.asi` build and do **not** link `ViceHook.lib`. Keep all config/RVA lookup resolving relative to `GetModuleFileNameW(hmod)` (`<LarpRoot>\mods\GotTwoApplesMP\`) with fallback to `<LarpRoot>\bin\GotTwoApples\rvas.json` so users who already have our menu don't have to maintain two copies of `rvas.json`!

### 5.2 Risks & Mitigations

| Risk | Severity | Mitigation |
|---|---|---|
| **LarpCity v1.3.0 changes `mods\` folder rules or defers `.dll` files** | Medium | Verify on friend's v1.3.0 install (test T1 below); user's own v1.3.0 logs already confirm `.dll` files (`ViceHook.dll`, `zSpotifyRadioTrial.dll`) load directly via `larp::mods`. |
| **Loader-lock deadlock in `GotTwoApplesMP.dll!DllMain`** | High | Keep `DllMain` identical in discipline to `proxy/src/lib.rs:281-294`: store `HMODULE`, call `DisableThreadLibraryCalls`, spawn one init thread (never wait/join or call `LoadLibrary`/`CreateFileMappingW` synchronously inside `DllMain`!). |
| **Standalone `larp.exe` DXGI IAT hook misses factory if another mod loads late or calls `CreateDXGIFactory` via `GetProcAddress`** | Medium | Patch `CreateDXGIFactory`, `CreateDXGIFactory1`, and `CreateDXGIFactory2` in `larp.exe`'s IAT immediately on init thread startup (20 s before `larp_gpu::host` runs), AND keep a Kiero-style dummy-swapchain fallback if no swapchain registers within 25 s. |
| **Keybind / `larp_hold` collision with Kerosene (`ViceHook.dll`)** | Medium | Pick a non-conflicting default MP open key (coordinate with S2; avoid Kerosene's open key and GotTwoApples's `F7` / `RB+Left`). Ensure `GotTwoApplesMP.dll` only asserts `hold_larp_pad` while its own minimal MP menu is actually open. |
| **Future `hookhub` ABI skew between mismatched `dxgi.dll` and `GotTwoApplesMP.dll` builds** | Medium | Bake `HUB_ABI_MAJOR` into the mapping name (`_v1_<pid>`); enforce strictly append-only minor versions; log a clear toast/log warning if a mismatched major mapping is detected. |
| **Standalone users missing `LARP_TRAINER=1` in `launch.ps1`** | Low | Have the MP installer add `$env:LARP_TRAINER = '1'` to `bin\launch.ps1` (matching `docs/INSTALL.md:13`), and make keyboard MP controls work fully even without it. |
| **Foreign third-party mod patches `0x0b0c9bd` with an inline `E9` detour** | Low | `hookhub` checks opcode before patching: chains cleanly over `E8 rel32`, refuses blindly overwriting `E9`/`FF 25` with a clear diagnostic log. |

### 5.3 Unverified Claims & Required In-Game Confirmation Tests

Everything below is explicitly **unverified in-game** and should be confirmed with short live tests before finalizing implementation:

1. **T1 — LarpCity v1.3.0 `mods\` loader verification (friend's v1.3.0 install):**
   - Drop a tiny probe `GotTwoApplesMP.dll` (logs `DllMain` + `GetModuleFileNameW` + timestamp) into `<LarpRoot>\mods\` alongside `ViceHook.dll` + `Kerosene.asi`.
   - **Confirm:** `play.log` shows `INFO larp::mods: mod loaded mod_name=GotTwoApplesMP path=...\mods\GotTwoApplesMP.dll` **exactly once**, runs **before** `mapped at` / `swap chain`, and `Kerosene.asi` still loads cleanly via ViceHook.
   - *(Also confirm exact SHA-256 match of `G:\GTA 6 Xbox\LarpCity\bin\larp.exe` against the analyzed `E:\Gta 6 xbox\larp-gwh\bin\larp.exe` v1.2.4 binary.)*
2. **T2 — Standalone DXGI IAT Present capture under `larp.exe` (v1.2.4 & v1.3.0, NO `bin\dxgi.dll`):**
   - Load probe `GotTwoApplesMP.dll` from `<LarpRoot>\mods\` with `bin\dxgi.dll` removed.
   - **Confirm:** Patching `larp.exe`'s IAT for `CreateDXGIFactory1`/`2` during `larp::mods` captures `larp_gpu::host`'s `IDXGISwapChain3` + direct `ID3D12CommandQueue` on first swapchain creation, `Present` fires every frame with 0.00 ms idle overhead, and `ResizeBuffers` / borderless toggle drains cleanly.
3. **T3 — Co-loaded `bin\dxgi.dll` + `mods\GotTwoApplesMP.dll` via `hookhub`:**
   - Launch with both DLLs present.
   - **Confirm:** (a) `GotTwoApplesMP.dll` sees `MenyooDX12ProxyMarker` and skips DXGI IAT patching; (b) whichever DLL finds `game_scarlett_master.exe` first publishes `title_image_base` in `HubShared` and the second DLL attaches immediately with zero 55 s timeout; (c) `main_tick`, `pause_safe_tick`, `cam_update` (FP/FreeCam before nametags), and single-submit `Present` all run in priority order; (d) opening/closing either menu independently keeps `0x5A52_4F58_0000` `menu_open` held without fighting.
4. **T4 — Coexistence with `ViceHook.dll` + `Kerosene.asi` (and ReShade/OptiScaler if used):**
   - Launch with `mods\ViceHook.dll` + `mods\Kerosene.asi` + `mods\GotTwoApplesMP.dll` (both with and without `bin\dxgi.dll`).
   - **Confirm:** Zero crashes, zero duplicate loads on v1.2.4 and v1.3.0, ViceHook's Direct2D overlay and our DX12 Present overlay both render cleanly in borderless mode, and Kerosene + MP ticks both run stably.
5. **T5 — (Only if ViceHook fiber fallback is ever reconsidered) `scrThread` TLS sensitivity check:**
   - Instrument whether any MP raw-RVA call (`spawn_coop_peer_ped`, `submit_vehicle_create`, `ScriptResourceBlip`, `set_entity_coords_no_offset_h`) reads `0x00A54D90` (`GetCurrentGtaScriptHandler`) or behaves differently when invoked with non-null `sm_CurrentThread`. *(Not needed if we stick with the recommended `hookhub` callsite path.)*
