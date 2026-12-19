# On Windows, a node started from an elevated shell runs without administrator rights, in the
# foreground and in the background: a command a member runs on it with `noos run` shows, through
# `whoami /groups`, the Administrators group used for deny only and a medium integrity level,
# while the shell itself has the group enabled at a high level. A foreground node started so
# stops on `noos stop`, and `noos start --foreground` exits 0.
#
# Record on Windows, in PowerShell, from the repo root, with that build of noos on the PATH:
#   vhs demos/windows-unelevated-node.tape
# from an elevated PowerShell.

Output demos/windows-unelevated-node.gif

Set Shell "pwsh"
Set FontSize 16
Set Width 1500
Set Height 760
Set TypingSpeed 35ms

# Two nodes, "desktop" and "laptop", each with its own data folder, on a local-only network, named
# so `noos run` and `noos accept-runs` take their names, with desktop accepting runs from laptop.
# This is done off camera, as is running noos once: Windows checks a program the first time it
# starts, which would otherwise be what the recording shows.
Hide
Type `$env:NOOS_NETWORK = "local"; $D = New-Item -ItemType Directory (Join-Path $env:TEMP ([guid]::NewGuid()))` Enter
Wait@120s />\s*$/
Type `function desktop { $env:NOOS_HOME = "$D\desktop"; noos @args }; function laptop { $env:NOOS_HOME = "$D\laptop"; noos @args }` Enter
Wait@120s />\s*$/
Type `function rights { $input | ConvertFrom-Csv | Where-Object 'Group Name' -Match 'Administrators|Mandatory Level' | Format-Table 'Group Name', Attributes | Out-String -Width 140 | ForEach-Object Trim }` Enter
Wait@120s />\s*$/
Type `noos --version | Out-Null; $code = desktop invite` Enter
Wait@180s />\s*$/
Type `laptop join $code; desktop name desktop; laptop name laptop` Enter
Wait@180s />\s*$/
Type `Start-Sleep 10; desktop accept-runs add laptop; desktop stop` Enter
Wait@180s />\s*$/
Type `function prompt { "> " }; Clear-Host` Enter
Wait@120s /^>\s*$/
Sleep 2s
Show

Type "# This shell is elevated:" Sleep 300ms Enter Wait@60s /^>\s*$/
Type "whoami /groups /fo csv | rights" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 2s

Type `$env:NOOS_HOME = "$D\desktop"; $node = Start-Process noos 'start', '--foreground' -WindowStyle Hidden -PassThru; Start-Sleep 3` Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 1s
Type "# A foreground node started from it runs without administrator rights:" Sleep 300ms Enter Wait@60s /^>\s*$/
Type "laptop run desktop '--' whoami /groups /fo csv | rights" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 3s
Type "desktop stop; $node.WaitForExit(); $node.ExitCode" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 2s

Type "# So does a node started in the background:" Sleep 300ms Enter Wait@60s /^>\s*$/
Type "desktop start; laptop run desktop '--' whoami /groups /fo csv | rights" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 3s

Hide
Type `laptop stop; desktop stop; Remove-Item -Recurse -Force $D` Enter
Sleep 10s
