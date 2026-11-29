# Packages noos.exe as the release's Windows zip: see .github/workflows/release-windows.yml.
param(
    [Parameter(Mandatory = $true)] [string] $Binary,
    [Parameter(Mandatory = $true)] [string] $OutDir,
    [string] $Sums
)

throw 'package-windows.ps1 is not written yet'
