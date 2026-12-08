# Install

Tide's Trainer is made for LarpCity (GTA 6 on PC through larp). It loads as `dxgi.dll` in `<LarpCity>\bin`, next to `larp.exe`.

## From the share zip

1. Unzip `TidesTrainer-<date>.zip` anywhere. Your LarpCity folder is the easiest place.
2. Close the game and `tides-server.exe` if they are running.
3. Double-click **Install Tide's Trainer**.
   - It looks for the folder that has `bin\larp.exe`. If it finds more than one it asks which. If it finds none it asks you to pick the folder.
   - If `bin\dxgi.dll` is not ours, it is copied to `bin\TidesTrainer-backup` first.
   - It copies `dxgi.dll` into `bin` and the data into `bin\TidesTrainer`. Previews you already have there are kept.
   - If `bin\launch.ps1` does not set `LARP_TRAINER`, it adds `$env:LARP_TRAINER = '1'` (the old file is backed up). The controller needs this to drive the menu.
4. Start the game the usual way (`series-x.cmd`) and press **F7**, or hold **RB** and press **D-pad Left** (R1 + Left on a PlayStation pad).

If Windows says "Windows protected your PC", click More info, then Run anyway.

## Remove

Double-click **Uninstall Tide's Trainer**. It removes our `dxgi.dll` and puts back the one from `bin\TidesTrainer-backup`, if there was one. Your settings stay in `bin\TidesTrainer`; delete that folder to remove them too.

## Moving from Menyoo DX12

An old `bin\menyooStuff` folder is renamed to `bin\TidesTrainer` by the installer, and again by the trainer on first start. An old `menyooConfig.ini` is still read, and the trainer saves to `TidesTrainer.ini`.

## Files

```text
<LarpCity>\bin\
├── dxgi.dll                    # the trainer
├── TidesTrainer-backup\        # what the installer replaced (old dxgi.dll, launch.ps1)
└── TidesTrainer\
    ├── TidesTrainer.ini        # settings
    ├── TidesTrainer.log        # log
    ├── names.json, rvas.json   # game data
    ├── languages\
    ├── Previews\vehicles\      # car photos, one PNG per car
    └── tides-server.exe        # co-op server (see README)
```

Other files (profile log, outfits, etc.) are created in `TidesTrainer` when you use those features.

## Building from source

See the Building section of the [README](../README.md). `scripts\make-share-zip.ps1` packs the zip from `target\release` and a working install:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\make-share-zip.ps1
```

By default it reads game data from `G:\GTA 6 Xbox\LarpCity\bin` (`-Install` changes that) and writes to `E:\Gta 6 xbox\TidesTrainer-share` (`-OutDir` changes that). It needs `dxgi.dll` and `tides-server.exe` built first.

If something does not work, see [KNOWN_ISSUES.md](KNOWN_ISSUES.md).
