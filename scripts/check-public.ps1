# SPDX-License-Identifier: GPL-3.0-or-later
<#
.SYNOPSIS
    Verifies repository hygiene before public open-source publication.
.DESCRIPTION
    Exits non-zero if the repository contains:
      - Any 'disasm' directory
      - Any file name or tracked text reference to the removed cover image
      - Any Windows user-profile home path
      - Any e-mail address
      - Any personal player IP address in the excluded prefix
      - Any Cargo.toml whose package license is not 'GPL-3.0-or-later'
    Scans tracked (and new non-ignored) text files under the repo, excluding
    LICENSE, LICENSES/, target/, and .git/.
#>

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$failures = [System.Collections.Generic.List[string]]::new()

# Construct literal tokens via concatenation so this script does not false-positive on itself.
$tokDiscordCover = 'discord' + '_cover'
$tokUsersWin     = 'C:' + '\Users\'
$tokUsersPosix   = 'C:' + '/Users/'
$tokIpPrefix     = '88.' + '97.'
$emailPattern    = '(?<![A-Za-z0-9._%+-])[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}(?![A-Za-z0-9.-])'
$ipPattern       = '(?<!\d)88\.97\.'

# 1. Check filesystem for any 'disasm' folder (excluding .git and target).
Get-ChildItem -LiteralPath $repoRoot -Directory -Recurse -Force -ErrorAction SilentlyContinue | ForEach-Object {
    $rel = $_.FullName.Substring($repoRoot.Length).TrimStart('\', '/').Replace('\', '/')
    if ($rel -match '^(?:\.git|target)(?:/|$)') { return }
    if ($_.Name -ieq 'disasm') {
        $failures.Add("Forbidden disasm directory present: $rel")
    }
}

# 2. Collect candidate files (tracked + new non-ignored files that exist on disk).
$files = [System.Collections.Generic.List[string]]::new()
$gitExe = Get-Command git -ErrorAction SilentlyContinue
if ($gitExe -and (Test-Path -LiteralPath (Join-Path $repoRoot '.git'))) {
    $gitFiles = & git -C $repoRoot ls-files --cached --others --exclude-standard
    foreach ($rf in $gitFiles) {
        $norm = $rf.Replace('\', '/')
        if ($norm -match '^(?:\.git|target)(?:/|$)') { continue }
        $full = Join-Path $repoRoot $rf
        if (Test-Path -LiteralPath $full -PathType Leaf) {
            $files.Add($norm)
        }
    }
} else {
    Get-ChildItem -LiteralPath $repoRoot -File -Recurse -Force -ErrorAction SilentlyContinue | ForEach-Object {
        $norm = $_.FullName.Substring($repoRoot.Length).TrimStart('\', '/').Replace('\', '/')
        if ($norm -match '^(?:\.git|target)(?:/|$)') { return }
        $files.Add($norm)
    }
}

$binaryExts = @('.png', '.jpg', '.jpeg', '.gif', '.bmp', '.ico', '.webp', '.exe', '.dll', '.lib', '.pdb', '.zip', '.7z', '.ttf', '.otf', '.woff', '.woff2', '.pyc', '.bin')

function Test-IsBinaryFile([string]$Path) {
    $ext = [System.IO.Path]::GetExtension($Path).ToLowerInvariant()
    if ($binaryExts -contains $ext) { return $true }
    try {
        $fs = [System.IO.File]::OpenRead($Path)
        try {
            $buf = New-Object byte[] 4096
            $read = $fs.Read($buf, 0, $buf.Length)
            for ($i = 0; $i -lt $read; $i++) {
                if ($buf[$i] -eq 0) { return $true }
            }
            return $false
        } finally {
            $fs.Dispose()
        }
    } catch {
        return $true
    }
}

foreach ($rel in ($files | Sort-Object -Unique)) {
    $full = Join-Path $repoRoot $rel

    # Check path-level bans regardless of binary/text or exclusions.
    if ($rel -match '(?:^|/)disasm(?:/|$)') {
        $failures.Add("Forbidden disasm path present: $rel")
    }
    if ($rel.IndexOf($tokDiscordCover, [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
        $failures.Add("Forbidden cover image path present: $rel")
    }

    # Exclude LICENSE and LICENSES/ from content scans.
    if ($rel -ieq 'LICENSE' -or $rel -match '^LICENSES/') {
        continue
    }

    # 3. Check Cargo.toml package licenses.
    if ($rel -ieq 'Cargo.toml' -or $rel -match '(?i)/Cargo\.toml$') {
        $lines = Get-Content -LiteralPath $full -Encoding UTF8
        $inPackage = $false
        $hasPackage = $false
        $foundLicense = $null
        foreach ($line in $lines) {
            $trimmed = $line.Trim()
            if ($trimmed -match '^\[([^\]]+)\]') {
                $section = $Matches[1].Trim()
                $inPackage = ($section -eq 'package')
                if ($inPackage) { $hasPackage = $true }
                continue
            }
            if ($inPackage -and $trimmed -match '^license\s*=\s*"([^"]+)"') {
                $foundLicense = $Matches[1]
            }
        }
        if ($hasPackage) {
            if ($null -eq $foundLicense) {
                $failures.Add("Cargo.toml missing [package] license: $rel")
            } elseif ($foundLicense -ne 'GPL-3.0-or-later') {
                $failures.Add("Cargo.toml license is '$foundLicense' (expected 'GPL-3.0-or-later'): $rel")
            }
        }
    }

    # 4. Text content scan.
    if (Test-IsBinaryFile $full) { continue }

    $lineNo = 0
    foreach ($line in [System.IO.File]::ReadLines($full)) {
        $lineNo++
        if ($line.IndexOf($tokDiscordCover, [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
            $failures.Add("Reference to $tokDiscordCover in ${rel}:${lineNo}")
        }
        if ($line.IndexOf($tokUsersWin, [System.StringComparison]::OrdinalIgnoreCase) -ge 0 -or
            $line.IndexOf($tokUsersPosix, [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
            $failures.Add("Local user path in ${rel}:${lineNo}")
        }
        if ($line -match $ipPattern) {
            $failures.Add("Personal IP ($tokIpPrefix*) in ${rel}:${lineNo}")
        }
        if ($line -match $emailPattern) {
            $failures.Add("E-mail address ('$($Matches[0])') in ${rel}:${lineNo}")
        }
    }
}

if ($failures.Count -gt 0) {
    Write-Error "check-public.ps1 failed with $($failures.Count) issue(s):`n - $($failures -join "`n - ")"
    exit 1
}

Write-Output "check-public.ps1: OK ($($files.Count) files checked, 0 issues)."
exit 0
