# The Windows zip a release gets: packaged from a build of noos.exe as the Release Windows
# workflow does, it holds one folder with noos.exe and the docs, its checksum file holds one
# line, and the noos.exe in it runs.
#
# Record on Windows, in PowerShell, from the repo root, with that build of noos on the PATH:
#   vhs demos/windows-release.tape

Output demos/windows-release.gif

Set Shell "pwsh"
Set FontSize 18
Set Width 1200
Set Height 560
# Each command waits for the prompt that follows it.
Set WaitPattern />\s*$/
Set TypingSpeed 35ms

# A temporary folder for the zip, and noos run once first, off camera: Windows checks a
# program the first time it starts, which would otherwise be what the recording shows.
Hide
Type `$D = New-Item -ItemType Directory (Join-Path $env:TEMP ([guid]::NewGuid()))` Enter
Type `noos --version | Out-Null; function prompt { "> " }; Clear-Host` Enter
Sleep 2s
Show

Type `./scripts/package-windows.ps1 -Binary (Get-Command noos).Source -OutDir $D; Get-ChildItem -Name $D` Sleep 300ms Enter
# Zipping and unzipping a debug build takes a while.
Wait@180s Sleep 2s
Type `tar -tf $D/noos-cli-x86_64-pc-windows-msvc.zip` Sleep 300ms Enter Sleep 2s
Type `Get-Content $D/noos-cli-x86_64-pc-windows-msvc.zip.sha256` Sleep 300ms Enter Sleep 2s
Type `tar -xf $D/noos-cli-x86_64-pc-windows-msvc.zip -C $D` Sleep 300ms Enter
Wait@180s Sleep 1s
Type `& $D/noos-cli-x86_64-pc-windows-msvc/noos.exe --version` Sleep 300ms Enter
Wait@60s Sleep 3s

Hide
Type `Remove-Item -Recurse -Force $D` Enter
Sleep 2s
