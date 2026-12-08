# Known Issues

Tide's Trainer is only set up for LarpCity. Paths below are relative to `<LarpCity>\bin`.

## The menu does not open

1. Check that `dxgi.dll` is in `bin`, next to `larp.exe`, and that the `TidesTrainer` folder is there too. Re-run **Install Tide's Trainer** if not.
2. Close the game, start it again, and open `TidesTrainer\TidesTrainer.log`.
   - No log file at all: the game never loaded `dxgi.dll`. Check the file is in the right folder and that antivirus did not remove it.
   - There is a log: the trainer loaded. Press **F7**, or hold **RB** and press **D-pad Left**. On a laptop with Fn-lock, try **Fn + F7**.
3. The hotkey is set in Settings, or in `TidesTrainer.ini` as `open_key = F10` (a key name or a VK number such as `121`).
4. Setting the environment variable `MENYOO_DX12=0` turns the trainer off without deleting `dxgi.dll`.

## The menu opens but options do nothing

The trainer finds game functions through addresses in `TidesTrainer\rvas.json`. They match one version of the game files, so a different version can leave options without effect. Features whose address is missing or zero show as off. After editing `rvas.json`, press **Ctrl + F7** to reload it without restarting.

## The controller does not work in the menu

larp has to be started with `LARP_TRAINER=1` so the trainer can hold the buttons it uses. The installer adds this to `bin\launch.ps1` if it is missing. A larp update can overwrite `launch.ps1` and drop it, so check it after updating.

## Another `dxgi.dll` (ReShade, OptiScaler, Special K)

The installer saves an existing, non-Tide `dxgi.dll` to `TidesTrainer-backup\dxgi.dll`. The proxy also loads `dxgi_chain.dll` or `dxgi.dll.bak` from `bin` if either exists. Do not save our own `dxgi.dll` as `dxgi.dll.bak`.

## Co-op

- It is a test feature (Testing > Online (P2P Co-Op)). Not everything has been tried in game.
- Everyone, the server included, must run the same build. An older build drops newer data without saying so.
- Traffic and NPCs are not shared: each game runs its own. A peer in a car is drawn in that car, but gunshots and damage are not sent, only the weapon in hand.
- Players outside your network need UDP port 7788 (or the port you chose) forwarded to the host.

## Vehicle photos

Cars show a preview in the spawner only when a photo for that exact car exists in `TidesTrainer\Previews\vehicles`. Vehicle Spawner > Photo Studio makes missing ones. It has not been confirmed to work in game yet. Opening the menu stops it, and running it again continues.

## Weather

There is no snow. The game's weather data has no snow type (the Snow Lab experiment showed nothing and was removed).

## Other

- **Weapons will not equip in some safe zones.** This is an engine restriction. Step outside the zone.
- **Vehicles spawn into water or walls.** Move to flat, open ground before spawning large vehicles.
- **FPS drops with the menu closed.** Leave the persistent HUD widgets (clock, coordinates, FPS and so on) off. The profiler (HUD Options > Performance Profiler) writes `TidesTrainer\profile.log`, which shows where the time goes.
