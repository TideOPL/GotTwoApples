# SPDX-License-Identifier: GPL-3.0-or-later
# Installs (or removes) GotTwoApples into a LarpCity / larp folder.
# Started by "Install GotTwoApples.cmd" / "Uninstall GotTwoApples.cmd" next to the "files" folder.
param([switch]$Uninstall)
$ErrorActionPreference = 'Stop'
$files = $PSScriptRoot
$root = Split-Path -Parent $files

function Say($text, $color = 'Gray') { Write-Host $text -ForegroundColor $color }

function Test-LarpFolder($dir) {
    $dir -and (Test-Path -LiteralPath (Join-Path $dir 'bin\larp.exe'))
}

# A folder holding bin\larp.exe, found from where this was unzipped, by searching, or by asking.
function Find-LarpFolder {
    $d = $root
    for ($i = 0; $i -lt 5 -and $d; $i++) {
        if (Test-LarpFolder $d) { return $d }
        if (Test-Path -LiteralPath (Join-Path $d 'larp.exe')) { return (Split-Path -Parent $d) }
        $d = Split-Path -Parent $d
    }

    Say 'Looking for your LarpCity folder (this can take a minute)...'
    $skip = 'Windows', 'ProgramData', 'AppData', '$Recycle.Bin', 'System Volume Information', 'node_modules', '.git', 'Program Files', 'Program Files (x86)'
    $found = New-Object System.Collections.Generic.List[string]
    $roots = Get-PSDrive -PSProvider FileSystem | Where-Object { $_.Used -gt 0 } | ForEach-Object { $_.Root }
    $roots += [Environment]::GetFolderPath('UserProfile')
    foreach ($r in $roots) {
        $level = @($r)
        for ($depth = 0; $depth -lt 5 -and $level.Count -gt 0; $depth++) {
            $next = @()
            foreach ($dir in $level) {
                if (Test-LarpFolder $dir) { if (-not $found.Contains($dir)) { $found.Add($dir) } ; continue }
                try {
                    $next += Get-ChildItem -LiteralPath $dir -Directory -Force -ErrorAction Stop |
                        Where-Object { $skip -notcontains $_.Name -and -not ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) } |
                        ForEach-Object { $_.FullName }
                } catch { }
            }
            $level = $next
        }
    }
    if ($found.Count -eq 1) { return $found[0] }
    if ($found.Count -gt 1) {
        Say ''
        Say 'Found more than one LarpCity folder:' 'Yellow'
        for ($i = 0; $i -lt $found.Count; $i++) { Say ("  {0}) {1}" -f ($i + 1), $found[$i]) }
        $pick = Read-Host 'Type the number to use'
        $n = 0
        if ([int]::TryParse($pick, [ref]$n) -and $n -ge 1 -and $n -le $found.Count) { return $found[$n - 1] }
        throw 'No folder picked.'
    }

    Say "Couldn't find it. Pick the LarpCity folder (the one with series-x.cmd in it)." 'Yellow'
    Add-Type -AssemblyName System.Windows.Forms
    $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
    $dlg.Description = "Pick your LarpCity folder (it has series-x.cmd and a bin folder in it)"
    if ($dlg.ShowDialog() -ne 'OK') { throw 'No folder picked.' }
    if (Test-LarpFolder $dlg.SelectedPath) { return $dlg.SelectedPath }
    if (Test-Path -LiteralPath (Join-Path $dlg.SelectedPath 'larp.exe')) { return (Split-Path -Parent $dlg.SelectedPath) }
    throw "That folder has no bin\larp.exe in it: $($dlg.SelectedPath)"
}

function Test-OurDll($path) {
    if (-not (Test-Path -LiteralPath $path)) { return $false }
    $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($path))
    # Recognise both GotTwoApples and pre-rename Tide's Trainer proxy DLLs.
    return $text.Contains('GotTwoApples') -or $text.Contains("Tide's Trainer")
}

$larp = Find-LarpFolder
$bin = Join-Path $larp 'bin'
$dll = Join-Path $bin 'dxgi.dll'
$backup = Join-Path $bin 'GotTwoApples-backup'
$legacyBackup = Join-Path $bin 'TidesTrainer-backup'
$dst = Join-Path $bin 'GotTwoApples'
$legacyTides = Join-Path $bin 'TidesTrainer'
$legacyMenyoo = Join-Path $bin 'menyooStuff'
Say ''
Say "LarpCity folder: $larp" 'Cyan'

function Test-GotTwoApplesRunning($dataDir) {
    if (Get-Process -Name larp, gottwoapples-server, tides-server -ErrorAction SilentlyContinue) {
        return $true
    }
    $cfExe = Join-Path $dataDir 'cloudflared.exe'
    $cfProcs = Get-Process -Name cloudflared -ErrorAction SilentlyContinue | Where-Object {
        try { $_.Path -ieq $cfExe } catch { $false }
    }
    return [bool]$cfProcs
}

while (Test-GotTwoApplesRunning $dst) {
    Say 'The game, co-op server, or GotTwoApples tunnel is running. Close it, then press Enter.' 'Yellow'
    [void](Read-Host)
}

if ($Uninstall) {
    if (Test-OurDll $dll) { Remove-Item -LiteralPath $dll -Force }
    foreach ($bk in $backup, $legacyBackup) {
        $old = Join-Path $bk 'dxgi.dll'
        if (Test-Path -LiteralPath $old) {
            Copy-Item -LiteralPath $old -Destination $dll -Force
            break
        }
    }
    # Remove both new and legacy server binaries and bundled tunnel binary if present.
    foreach ($srv in (Join-Path $dst 'gottwoapples-server.exe'), (Join-Path $dst 'cloudflared.exe'), (Join-Path $dst 'tunnel-url.txt'), (Join-Path $dst 'tides-server.exe'), (Join-Path $legacyTides 'tides-server.exe')) {
        if (Test-Path -LiteralPath $srv) { Remove-Item -LiteralPath $srv -Force }
    }
    Say ''
    Say 'GotTwoApples removed.' 'Green'
    if (Test-Path -LiteralPath $dst) {
        Say "Your settings are still in $dst (delete that folder too if you want them gone)."
    }
    if (Test-Path -LiteralPath $legacyTides) {
        Say "Legacy folder $legacyTides still exists (delete it if you no longer need it)."
    }
    return
}

# 1. dxgi.dll: keep whatever was there before (if it isn't ours) so uninstalling puts it back.
if (-not (Test-Path -LiteralPath $backup) -and (Test-Path -LiteralPath $legacyBackup)) {
    Rename-Item -LiteralPath $legacyBackup -NewName 'GotTwoApples-backup'
}
New-Item -ItemType Directory -Force $backup | Out-Null
if ((Test-Path -LiteralPath $dll) -and -not (Test-OurDll $dll) -and -not (Test-Path -LiteralPath (Join-Path $backup 'dxgi.dll'))) {
    Copy-Item -LiteralPath $dll -Destination (Join-Path $backup 'dxgi.dll')
    Say "Backed up the old dxgi.dll to $backup"
}
Copy-Item -LiteralPath (Join-Path $files 'dxgi.dll') -Destination $dll -Force

# 2. Data folder: migrate legacy installs (keeping user ini + saves), remove old tides-server.exe, then copy new game data.
$src = Join-Path $files 'GotTwoApples'
if (Test-Path -LiteralPath $legacyTides) {
    $oldServer = Join-Path $legacyTides 'tides-server.exe'
    if (Test-Path -LiteralPath $oldServer) { Remove-Item -LiteralPath $oldServer -Force }
    if (-not (Test-Path -LiteralPath $dst)) {
        Rename-Item -LiteralPath $legacyTides -NewName 'GotTwoApples'
        Say "Migrated $legacyTides -> $dst"
    } else {
        # Both folders exist: preserve user ini + saves that are not already in GotTwoApples.
        Get-ChildItem -LiteralPath $legacyTides -Recurse -File | ForEach-Object {
            $rel = $_.FullName.Substring($legacyTides.Length + 1)
            if ($rel -ieq 'tides-server.exe') { return }
            $to = Join-Path $dst $rel
            if (-not (Test-Path -LiteralPath $to)) {
                New-Item -ItemType Directory -Force (Split-Path -Parent $to) | Out-Null
                Copy-Item -LiteralPath $_.FullName -Destination $to
            }
        }
        Say "Merged user files from $legacyTides into $dst"
    }
} elseif (-not (Test-Path -LiteralPath $dst) -and (Test-Path -LiteralPath $legacyMenyoo)) {
    Rename-Item -LiteralPath $legacyMenyoo -NewName 'GotTwoApples'
    Say "Migrated $legacyMenyoo -> $dst"
}

New-Item -ItemType Directory -Force $dst | Out-Null

# Remove any leftover old server binary and migrate legacy ini names inside GotTwoApples.
$leftoverServer = Join-Path $dst 'tides-server.exe'
if (Test-Path -LiteralPath $leftoverServer) { Remove-Item -LiteralPath $leftoverServer -Force }

$oldIni = Join-Path $dst 'TidesTrainer.ini'
$newIni = Join-Path $dst 'GotTwoApples.ini'
if ((Test-Path -LiteralPath $oldIni) -and -not (Test-Path -LiteralPath $newIni)) {
    Rename-Item -LiteralPath $oldIni -NewName 'GotTwoApples.ini'
    Say 'Migrated TidesTrainer.ini -> GotTwoApples.ini'
}

$oldSrvIni = Join-Path $dst 'tides-server.ini'
$newSrvIni = Join-Path $dst 'gottwoapples-server.ini'
if ((Test-Path -LiteralPath $oldSrvIni) -and -not (Test-Path -LiteralPath $newSrvIni)) {
    Rename-Item -LiteralPath $oldSrvIni -NewName 'gottwoapples-server.ini'
    Say 'Migrated tides-server.ini -> gottwoapples-server.ini'
}

Get-ChildItem -LiteralPath $src -Recurse -File | ForEach-Object {
    $rel = $_.FullName.Substring($src.Length + 1)
    $to = Join-Path $dst $rel
    New-Item -ItemType Directory -Force (Split-Path -Parent $to) | Out-Null
    $keep = ($rel -like 'Previews\*') -and (Test-Path -LiteralPath $to)
    if (-not $keep) { Copy-Item -LiteralPath $_.FullName -Destination $to -Force }
}

# 3. launch.ps1 must ask larp for the trainer page (LARP_TRAINER=1) so the pad works in the menu.
$launch = Join-Path $bin 'launch.ps1'
if (Test-Path -LiteralPath $launch) {
    $text = Get-Content -LiteralPath $launch -Raw
    if ($text -notmatch "LARP_TRAINER\s*=\s*'1'") {
        Copy-Item -LiteralPath $launch -Destination (Join-Path $backup 'launch.ps1') -Force
        $line = "`$env:LARP_TRAINER = '1'   # GotTwoApples: lets the controller drive the menu"
        if ($text -match '(?m)^\$env:LARP_DATA_DIR[^\r\n]*') {
            $text = $text -replace '(?m)^(\$env:LARP_DATA_DIR[^\r\n]*)', "`$1`r`n$line"
        } else {
            $text = $text -replace '(?m)^(\$logs\s*=)', "$line`r`n`$1"
        }
        Set-Content -LiteralPath $launch -Value $text -NoNewline -Encoding UTF8
        Say 'Turned on the trainer switch in launch.ps1.'
    }
} else {
    Say "No bin\launch.ps1 found: if the controller doesn't work in the menu, set LARP_TRAINER=1 when starting larp." 'Yellow'
}

Say ''
Say 'GotTwoApples is installed.' 'Green'
Say 'Start the game the usual way (series-x.cmd).'
Say 'Open the menu with F7, or hold RB and press D-pad Left (R1 + Left on a PlayStation pad).'
