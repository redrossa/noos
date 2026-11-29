# install.ps1 on a Windows PC: a dry run, an install of this build from a local archive, a
# node started on it, then an upgrade to the latest release from GitHub, which restarts the
# node on the new noos.exe. Each install runs the script as `irm ... | iex` does.
#
# Record on Windows, in PowerShell, from the repo root, with that build of noos on the PATH:
#   vhs demos/windows-install.tape
#
# It installs into a temporary folder and adds that folder to the user's PATH, which the
# hidden steps at the end put back as it was.

Output demos/windows-install.gif

Set Shell "pwsh"
Set FontSize 16
Set Width 1400
Set Height 720
# Each command waits for the prompt that follows it.
Set WaitPattern />\s*$/
Set TypingSpeed 30ms

# A temporary folder for the install, the node's data and this build's zip, packaged as the
# release's. The user's PATH is kept to put back, and the build's own noos leaves this
# session's PATH, so `noos` is the installed one.
Hide
Type `$D = New-Item -ItemType Directory (Join-Path $env:TEMP ([guid]::NewGuid())); $Env = Get-Item HKCU:\Environment; $PathBefore = $Env.GetValue('Path', $null, 'DoNotExpandEnvironmentNames'); $KindBefore = if ($null -ne $PathBefore) { $Env.GetValueKind('Path') }` Enter
Type `$Build = (Get-Command noos).Source; $env:Path = ($env:Path -split ';' | Where-Object { $_ -and -not (Test-Path (Join-Path $_ 'noos.exe')) }) -join ';'` Enter
Type `./scripts/package-windows.ps1 -Binary $Build -OutDir "$D\zip"` Enter
Wait@300s
Type `$env:NOOS_INSTALL_DIR = "$D\Programs\noos"; $env:NOOS_HOME = "$D\home"; $env:NOOS_NETWORK = "local"; function prompt { "> " }; Clear-Host` Enter
Sleep 2s
Show

Type `$env:NOOS_DRY_RUN = "1"; Get-Content -Raw .\install.ps1 | iex` Sleep 300ms Enter
Wait@60s Sleep 3s
Type `$env:NOOS_DRY_RUN = ""; $env:NOOS_TEST_ARCHIVE = "$D\zip\noos-cli-x86_64-pc-windows-msvc.zip"` Sleep 300ms Enter
Wait Sleep 500ms
Type `Get-Content -Raw .\install.ps1 | iex` Sleep 300ms Enter
# Unzipping a debug build takes a while.
Wait@300s Sleep 2s
Type `noos start; noos status; noos --version` Sleep 300ms Enter
Wait@60s Sleep 2s
Type `$env:NOOS_TEST_ARCHIVE = ""; Get-Content -Raw .\install.ps1 | iex` Sleep 300ms Enter
Wait@300s Sleep 2s
Type `noos status; noos --version` Sleep 300ms Enter
Wait@60s Sleep 4s

# The node stopped, the user's PATH put back, and the folder removed.
Hide
Type `noos stop; if ($null -eq $PathBefore) { Remove-ItemProperty HKCU:\Environment -Name Path } else { Set-ItemProperty HKCU:\Environment -Name Path -Value $PathBefore -Type $KindBefore }` Enter
Wait@60s
Type `Set-Location $HOME; Remove-Item -Recurse -Force $D` Enter
Sleep 3s
