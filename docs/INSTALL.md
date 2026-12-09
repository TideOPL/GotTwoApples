# Install

GotTwoApples is built for GTA VI Xbox `1.0.2.1` running under LarpCity (`larp.exe`). It loads as `dxgi.dll` in `<LarpCity folder>\bin`, next to `larp.exe`.

## From the share zip

1. Unzip `GotTwoApples-<date>.zip` anywhere (your LarpCity folder is convenient).
2. Close the game and `gottwoapples-server.exe` if they are running.
3. Double-click **`Install GotTwoApples.cmd`**.
   - It searches for the folder containing `bin\larp.exe`. If it finds more than one, it asks which to use; if it finds none, it prompts you to pick the folder.
   - If an existing non-GotTwoApples `bin\dxgi.dll` is present, it is backed up to `bin\GotTwoApples-backup` first.
   - It copies `dxgi.dll` into `bin\` and the data files into `bin\GotTwoApples\`. Existing vehicle previews are kept.
   - If `bin\launch.ps1` does not set `LARP_TRAINER`, it adds `$env:LARP_TRAINER = '1'` (backing up the old file). Controller menu navigation needs this.
4. Start the game as usual (`series-x.cmd`) and press **F7**, or hold **RB** and press **D-pad Left** (**R1 + Left** on PlayStation controllers).

If Windows SmartScreen shows "Windows protected your PC", click **More info**, then **Run anyway** (or build from source — see [README.md](../README.md)).

## Remove

Double-click **`Uninstall GotTwoApples.cmd`**. It removes GotTwoApples's `dxgi.dll` and restores any previous `dxgi.dll` from `bin\GotTwoApples-backup`. Your settings remain in `bin\GotTwoApples\`; delete that folder if you want to remove them too.

## Migrating from Tide's Trainer or Menyoo DX12

An existing `bin\TidesTrainer\` (or `bin\menyooStuff\`) folder is migrated automatically to `bin\GotTwoApples\` by the installer and on first launch. Existing `TidesTrainer.ini` or `menyooConfig.ini` settings are imported and saved to `GotTwoApples.ini`.

## Installed files

```text
<LarpCity folder>\bin\
├── dxgi.dll                       # GotTwoApples DX12 proxy & trainer
├── GotTwoApples-backup\           # backups of replaced files (old dxgi.dll, launch.ps1)
└── GotTwoApples\
    ├── GotTwoApples.ini           # trainer settings
    ├── GotTwoApples.log           # runtime & co-op log
    ├── names.json, rvas.json      # game metadata and RVAs
    ├── languages\                 # UI translations
    ├── Previews\vehicles\         # optional vehicle preview PNGs
    ├── gottwoapples-server.exe    # standalone dedicated co-op server
    └── gottwoapples-server.ini    # dedicated co-op server config
```

Additional files (performance profile logs, saved outfits, saved vehicles, spooner files) are created inside `bin\GotTwoApples\` when you use those features.

## Building from source

See the Building section of [README.md](../README.md). After building `dxgi.dll` and `gottwoapples-server.exe` in release mode, `scripts\make-share-zip.ps1` packs the installable zip:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\make-share-zip.ps1 -Install "<LarpCity folder>\bin" -OutDir "<output folder>"
```

If something does not work, see [KNOWN_ISSUES.md](KNOWN_ISSUES.md).
