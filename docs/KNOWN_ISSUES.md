# Known Issues

GotTwoApples targets GTA VI Xbox `1.0.2.1` running under LarpCity. Paths below are relative to `<LarpCity folder>\bin`.

## The menu does not open

1. Check that `dxgi.dll` is in `bin\`, next to `larp.exe`, and that the `bin\GotTwoApples\` folder exists. Re-run **`Install GotTwoApples.cmd`** if not.
2. Close the game, start it again, and open `GotTwoApples\GotTwoApples.log`.
   - **No log file at all:** the game never loaded `dxgi.dll`. Confirm `dxgi.dll` is in `bin\` and was not quarantined by antivirus software.
   - **There is a log:** GotTwoApples loaded. Press **F7**, or hold **RB** and press **D-pad Left**. On laptops with Fn-lock enabled, try **Fn + F7**.
3. You can change the hotkey in **Settings**, or edit `GotTwoApples.ini` (`open_key = F10`, using a key name or a Windows VK number such as `121`).
4. Setting the environment variable `MENYOO_DX12=0` disables GotTwoApples without deleting `dxgi.dll`.

## The menu opens but options do nothing

GotTwoApples locates game functions through addresses in `GotTwoApples\rvas.json`, which match GTA VI Xbox `1.0.2.1`. A different build or a missing/zero key disables only the features that depend on that key. After editing `rvas.json`, press **Ctrl + F7** to hot-reload it without restarting.

## The controller does not work in the menu

LarpCity must be launched with `LARP_TRAINER=1` so GotTwoApples can intercept menu buttons cleanly. The installer adds `$env:LARP_TRAINER = '1'` to `bin\launch.ps1` if it is missing. A LarpCity update may overwrite `launch.ps1`, so re-check it (or re-run `Install GotTwoApples.cmd`) after updating LarpCity.

## Chaining another `dxgi.dll` (ReShade, OptiScaler, Special K)

The installer backs up any existing non-GotTwoApples `dxgi.dll` to `GotTwoApples-backup\dxgi.dll`. The proxy also chains `dxgi_chain.dll` or `dxgi.dll.bak` in `bin\` if present. Never rename GotTwoApples's own `dxgi.dll` to `dxgi.dll.bak` (that would cause infinite recursion).

## Co-op (Experimental)

- Co-op is experimental (**Testing > Online (P2P Co-Op)**). Expect rough edges, desync, and active iteration.
- **Everyone, including the dedicated server, must run the same build.** Older builds silently drop newer extension records.
- Remote players outside your LAN need UDP port `7788` (or your configured port) forwarded to the host, or UPnP enabled on the router, plus Windows Firewall permission for `gottwoapples-server.exe` (or `larp.exe` when hosting in-game).
- Keep `[GotTwoApples]` lines from `GotTwoApples.log` on **both** machines when reporting co-op bugs.

## Vehicle photos

Cars show a preview card in Vehicle Spawner only when a matching PNG exists in `GotTwoApples\Previews\vehicles\`. **Vehicle Spawner > Photo Studio** can generate missing ones (experimental; opening the menu pauses it, and running it again resumes).

## Weather

There is no snow weather type in the game's weather data.

## Other

- **Weapons will not equip in some safe zones.** This is an engine restriction; step outside the zone.
- **Vehicles spawn into water or walls.** Move to flat, open ground before spawning large vehicles.
- **FPS drops with the menu closed.** Leave persistent HUD widgets off. **HUD Options > Performance Profiler** writes `GotTwoApples\profile.log` to help identify where frame time goes.
- **GPU device removed (`0x887A0005`).** Check `<LarpCity folder>\logs\play.log.err`; this is typically a GPU/emulator crash in `larp.exe` rather than the trainer.
