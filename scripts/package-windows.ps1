# Packages noos.exe as the release's Windows zip, which .github/workflows/release-windows.yml
# adds to every release:
#
#   powershell -File scripts/package-windows.ps1 -Binary <noos.exe> -OutDir <folder> [-Sums <sha256.sum>]
#
# Writes <folder>\noos-cli-x86_64-pc-windows-msvc.zip, which holds one folder of that name
# with noos.exe, LICENSE, README.md and CHANGELOG.md, the files of dist's other archives. Next
# to it, noos-cli-x86_64-pc-windows-msvc.zip.sha256 holds the zip's line in the format dist
# writes its checksums in: `<sha256> *<file>`. With -Sums, that line also goes into the
# release's sha256.sum, among dist's lines in name order as dist sorts them, replacing an
# earlier line for the zip.
#
# dist can't make this zip itself: its zips hold their files at the top, with no folder.
# Runs in Windows PowerShell 5.1, which every Windows PC has, and in PowerShell 7. A failure
# leaves no zip or checksum file behind.

param(
    [Parameter(Mandatory = $true)] [string] $Binary,
    [Parameter(Mandatory = $true)] [string] $OutDir,
    [string] $Sums
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$name = 'noos-cli-x86_64-pc-windows-msvc'
$repo = Split-Path -Parent $PSScriptRoot

# .NET resolves relative paths against the process's folder, not PowerShell's location.
function Get-FullPath([string] $Path) {
    $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
}

$files = [ordered]@{
    'noos.exe'     = Get-FullPath $Binary
    'LICENSE'      = Join-Path $repo 'LICENSE'
    'README.md'    = Join-Path $repo 'README.md'
    'CHANGELOG.md' = Join-Path $repo 'CHANGELOG.md'
}
foreach ($file in $files.Values) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
        throw "package-windows: $file does not exist"
    }
}

$OutDir = Get-FullPath $OutDir
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$zip = Join-Path $OutDir "$name.zip"
$sha256 = "$zip.sha256"
$utf8 = New-Object System.Text.UTF8Encoding $false

try {
    Remove-Item -LiteralPath $zip, $sha256 -ErrorAction SilentlyContinue

    # Entries are named with `/`, as zips require, and the folder has an entry of its own, as
    # it does in dist's tarballs.
    $archive = [System.IO.Compression.ZipFile]::Open($zip, 'Create')
    try {
        $archive.CreateEntry("$name/") | Out-Null
        foreach ($file in $files.GetEnumerator()) {
            [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $archive, $file.Value, "$name/$($file.Key)", 'Optimal') | Out-Null
        }
    } finally {
        $archive.Dispose()
    }

    # .NET's SHA-256 rather than Get-FileHash, which a Windows PowerShell started from
    # PowerShell 7 may not find.
    $hasher = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $hasher.ComputeHash([System.IO.File]::ReadAllBytes($zip))
    } finally {
        $hasher.Dispose()
    }
    $hash = -join ($bytes | ForEach-Object { $_.ToString('x2') })
    $line = "$hash *$name.zip"
    [System.IO.File]::WriteAllText($sha256, "$line`n", $utf8)
} catch {
    Remove-Item -LiteralPath $zip, $sha256 -ErrorAction SilentlyContinue
    throw
}

if ($Sums) {
    $Sums = Get-FullPath $Sums
    # dist's lines, each `<sha256> *<file>`, stay as they are. The zip's goes before the first
    # line whose file sorts after it, comparing bytes, or else after the last line.
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($old in [System.IO.File]::ReadAllText($Sums, $utf8).Split("`n")) {
        if (-not $old.EndsWith(" *$name.zip")) {
            $lines.Add($old)
        }
    }
    $at = -1
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $parts = $lines[$i] -split ' \*', 2
        if ($parts.Count -ne 2) {
            continue
        }
        if ([string]::CompareOrdinal($parts[1], "$name.zip") -gt 0) {
            $at = $i
            break
        }
        $at = $i + 1
    }
    if ($at -lt 0) {
        $at = 0
    }
    $lines.Insert($at, $line)
    [System.IO.File]::WriteAllText($Sums, [string]::Join("`n", $lines), $utf8)
}
