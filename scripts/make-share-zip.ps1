# Builds the zip to give to friends: double-click installer, trainer, and its game data.
#   powershell -ExecutionPolicy Bypass -File scripts\make-share-zip.ps1
# Data comes from the working install (names.json, rvas.json, languages, vehicle photos), so take
# photos with the Photo Studio first if they should be included.
param(
    [string]$Install = 'G:\GTA 6 Xbox\LarpCity\bin',
    [string]$OutDir = 'E:\Gta 6 xbox\TidesTrainer-share'
)
$ErrorActionPreference = 'Stop'
$src = Split-Path -Parent $PSScriptRoot
$share = Join-Path $PSScriptRoot 'share'
$dll = Join-Path $src 'target\release\dxgi.dll'
if (-not (Test-Path -LiteralPath $dll)) { throw "build first: no $dll" }
$data = Join-Path $Install 'TidesTrainer'

$stamp = Get-Date -Format 'yyyy-MM-dd'
$stage = Join-Path $env:TEMP "TidesTrainer-share-$stamp"
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
$files = Join-Path $stage 'files'
$tt = Join-Path $files 'TidesTrainer'
New-Item -ItemType Directory -Force $tt | Out-Null

Copy-Item -LiteralPath (Join-Path $share "Install Tide's Trainer.cmd") -Destination $stage
Copy-Item -LiteralPath (Join-Path $share "Uninstall Tide's Trainer.cmd") -Destination $stage
Copy-Item -LiteralPath (Join-Path $share 'READ ME.txt') -Destination $stage
Copy-Item -LiteralPath (Join-Path $src 'LICENSE') -Destination (Join-Path $stage 'LICENSE.txt')
Copy-Item -LiteralPath (Join-Path $share 'install.ps1') -Destination $files
Copy-Item -LiteralPath $dll -Destination $files
$server = Join-Path $src 'target\release\tides-server.exe'
if (-not (Test-Path -LiteralPath $server)) { throw "build first: no $server" }

foreach ($f in 'names.json', 'rvas.json') {
    Copy-Item -LiteralPath (Join-Path $data $f) -Destination $tt
}
Copy-Item -LiteralPath (Join-Path $data 'languages') -Destination $tt -Recurse
Copy-Item -LiteralPath $server -Destination $tt
$photos = Join-Path $data 'Previews\vehicles'
$nPhotos = 0
if (Test-Path -LiteralPath $photos) {
    $pngs = Get-ChildItem -LiteralPath $photos -Filter *.png
    $nPhotos = @($pngs).Count
    if ($nPhotos -gt 0) {
        $to = Join-Path $tt 'Previews\vehicles'
        New-Item -ItemType Directory -Force $to | Out-Null
        $pngs | Copy-Item -Destination $to
    }
}

New-Item -ItemType Directory -Force $OutDir | Out-Null
$zip = Join-Path $OutDir "TidesTrainer-$stamp.zip"
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip
Remove-Item -LiteralPath $stage -Recurse -Force
$mb = [math]::Round((Get-Item -LiteralPath $zip).Length / 1MB, 1)
Write-Host "Made $zip ($mb MB, $nPhotos vehicle photos)"
