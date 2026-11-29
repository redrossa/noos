# Nodes on a Windows PC: one in the background, two in a network that list and ping each
# other, and one in the foreground that Ctrl+C stops.
#
# Record on Windows, in PowerShell, from the repo root, with that build of noos on the PATH:
#   vhs demos/windows.tape

Output demos/windows.gif

Set Shell "pwsh"
Set FontSize 18
Set Width 1200
Set Height 640
Set TypingSpeed 35ms

# "desktop" keeps its data in the default folder, %LOCALAPPDATA%\noos, of a temporary
# LOCALAPPDATA; "laptop" and "tablet" in their own folders, through NOOS_HOME. All on a
# local-only network. noos runs once first, off camera: Windows checks a program the first
# time it starts, which would otherwise be what the recording shows.
Hide
Type `$env:NOOS_NETWORK = "local"; $D = New-Item -ItemType Directory (Join-Path $env:TEMP ([guid]::NewGuid()))` Enter
Type `function desktop { $env:NOOS_HOME = ""; $env:LOCALAPPDATA = "$D"; noos @args }` Enter
Type `function laptop { $env:NOOS_HOME = "$D\laptop"; noos @args }` Enter
Type `function tablet { $env:NOOS_HOME = "$D\tablet"; noos @args }` Enter
Type `noos --version | Out-Null; function prompt { "> " }; Clear-Host` Enter
Sleep 2s
Show

Type "desktop start; desktop status" Sleep 300ms Enter Sleep 2s
Type "laptop join (desktop invite)" Sleep 300ms Enter Sleep 2s
Type "laptop net" Sleep 300ms Enter Sleep 2s
Type "laptop ping ((desktop net) -match '^self' -split '\s+')[1]" Sleep 300ms Enter Sleep 2s
Type "tablet start --foreground" Sleep 300ms Enter Sleep 2s
Ctrl+C Sleep 2s
Type `"exit $LASTEXITCODE"; tablet status` Sleep 300ms Enter Sleep 3s

Hide
Type `laptop stop; desktop stop; Remove-Item -Recurse -Force $D` Enter
Sleep 3s
