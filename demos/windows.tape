# Two nodes on a Windows PC form a network, list it, and ping each other.
#
# Record on Windows, in PowerShell, from the repo root, with that build of noos on the PATH:
#   vhs demos/windows.tape
#
# The pauses after a start are long enough for a machine where a node takes 5 seconds to
# start, as on an account that WMI refuses.

Output demos/windows.gif

Set Shell "pwsh"
Set FontSize 18
Set Width 1200
Set Height 640
Set TypingSpeed 35ms

# "desktop" keeps its data in the default folder, %LOCALAPPDATA%\noos, of a temporary
# LOCALAPPDATA; "laptop" in its own folder, through NOOS_HOME. Both on a local-only network.
Hide
Type `$env:NOOS_NETWORK = "local"; $D = New-Item -ItemType Directory (Join-Path $env:TEMP ([guid]::NewGuid()))` Enter
Type `function desktop { $env:NOOS_HOME = ""; $env:LOCALAPPDATA = "$D"; noos @args }` Enter
Type `function laptop { $env:NOOS_HOME = "$D\laptop"; noos @args }` Enter
Type `function prompt { "> " }; Clear-Host` Enter
Show

Type "desktop start; desktop status" Sleep 300ms Enter Sleep 8s
Type `desktop start --foreground; "exit $LASTEXITCODE"` Sleep 300ms Enter Sleep 2s
Type "laptop join (desktop invite)" Sleep 300ms Enter Sleep 10s
Type "laptop net" Sleep 300ms Enter Sleep 2s
Type "laptop ping ((desktop net) -match '^self' -split '\s+')[1]" Sleep 300ms Enter Sleep 3s

Hide
Type `laptop stop; desktop stop; Remove-Item -Recurse -Force $D` Enter
Sleep 4s
