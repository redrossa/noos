# Install or upgrade noos on Windows from a release of redrossa/noos:
#
#   irm https://raw.githubusercontent.com/redrossa/noos/main/install.ps1 | iex
#
# Runs in Windows PowerShell 5.1 and PowerShell 7, with no GitHub login or token and no
# administrator. It installs noos.exe from the latest release's
# noos-cli-x86_64-pc-windows-msvc.zip, which ARM64 PCs run under Windows' x64 emulation.
#
# Environment:
#   NOOS_VERSION       The release to install, as vX.Y.Z (default: the latest)
#   NOOS_INSTALL_DIR   The folder to install noos.exe in (default: %LOCALAPPDATA%\Programs\noos)
#   NOOS_DRY_RUN       1 to print the target, version, download and install path, and change
#                      nothing
#   NOOS_TEST_ARCHIVE  For tests only: install this local noos-cli-x86_64-pc-windows-msvc.zip,
#                      with its .sha256 beside it, instead of downloading a release
#
# Everything it prints goes to stderr, as `noos-install: <message>`. The zip's sha256 is
# checked before anything is installed. A node running on the noos.exe at the install path is
# stopped, and started again on the new one; no node is started otherwise. Last, the install
# folder is added to the user's PATH, unless the user's or the machine's PATH has it.
#
# Everything is inside one script block, so `| iex` leaves no variables or functions behind,
# and a download cut short is a script that doesn't parse, which runs nothing. Run as a file,
# it exits 0 or 1; run with `| iex`, it sets $LASTEXITCODE instead, so a failure doesn't close
# the window.

# The argument is whether this is a script file run by itself: the File of a script block
# written here is this file, and nothing for text run by Invoke-Expression.
& {
    param([bool] $AsFile)

    $ErrorActionPreference = 'Stop'
    # Windows PowerShell draws a progress bar for every download, which also slows it down.
    $ProgressPreference = 'SilentlyContinue'

    $Repo = 'redrossa/noos'
    $Target = 'x86_64-pc-windows-msvc'
    $Name = "noos-cli-$Target"
    $Zip = "$Name.zip"
    $Sha = "$Zip.sha256"
    $UserKey = 'HKCU:\Environment'
    $MachineKey = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment'

    # What Fail throws, after printing its error line, to end the install.
    $Stop = 'noos-install: stopped'

    # What the steps leave behind until the install is done, removed on the way out.
    $Left = @{ Temp = $null; Staged = $null; Created = @() }

    function Say([string] $Message) {
        [Console]::Error.WriteLine("noos-install: $Message")
    }

    function Fail([string] $Message) {
        Say "error: $Message"
        throw $Stop
    }

    # $Path as an absolute folder with no `.` or `..` parts and no trailing backslash except on
    # a drive root, taken relative to PowerShell's current folder. $null for a path Windows
    # can't have: one with a character no file name may hold, or a colon not after a drive
    # letter. The parts are worked out here rather than with .NET's GetFullPath, which in
    # Windows PowerShell 5.1 also lengthens short names such as RUNNER~1, and in PowerShell 7
    # doesn't, so the two would show different paths.
    function Resolve-Folder([string] $Path) {
        if ($Path -match '[\x00-\x1f"<>|?*]' -or $Path.LastIndexOf(':') -gt 1 -or
            ($Path.IndexOf(':') -ge 0 -and $Path -notmatch '\A[A-Za-z]:')) {
            return $null
        }
        $full = $Path.Replace('/', '\')
        if ($full -notmatch '\A([A-Za-z]:\\|\\\\)') {
            try {
                $here = (Get-Location -PSProvider FileSystem).ProviderPath.Replace('/', '\')
                if ($full -match '\A[A-Za-z]:') {
                    # Relative to that drive's current folder, which only Windows knows.
                    $full = [IO.Path]::GetFullPath($full)
                } elseif ($full.StartsWith('\')) {
                    if ($here -notmatch '\A([A-Za-z]:|\\\\[^\\]+\\[^\\]+)') {
                        return $null
                    }
                    $full = $Matches[1] + $full
                } else {
                    $full = "$here\$full"
                }
            } catch {
                return $null
            }
        }
        if ($full -match '\A([A-Za-z]:)(\\.*)?\z') {
            $root = $Matches[1] + '\'
            $rest = $Matches[2]
        } elseif ($full -match '\A(\\\\[^\\]+\\[^\\]+)(\\.*)?\z') {
            $root = $Matches[1]
            $rest = $Matches[2]
        } else {
            return $null
        }
        $parts = New-Object System.Collections.Generic.List[string]
        foreach ($part in ([string] $rest).Split('\')) {
            if ($part -eq '' -or $part -eq '.') {
                continue
            }
            if ($part -eq '..') {
                if ($parts.Count -gt 0) {
                    $parts.RemoveAt($parts.Count - 1)
                }
                continue
            }
            $parts.Add($part)
        }
        if ($parts.Count -eq 0) {
            return $root
        }
        $root.TrimEnd('\') + '\' + ($parts -join '\')
    }

    function Join-Exe([string] $Folder) {
        if ($Folder.EndsWith('\') -or $Folder.EndsWith('/')) {
            return "${Folder}noos.exe"
        }
        "$Folder\noos.exe"
    }

    # Runs a program with one argument and no console of its own, in this environment, and
    # returns its exit code and stdout, or $null when it doesn't start. Its stderr is read and
    # dropped: only the installer's own lines are printed.
    function Invoke-Program([string] $Path, [string] $Argument) {
        $info = New-Object System.Diagnostics.ProcessStartInfo
        $info.FileName = $Path
        $info.Arguments = $Argument
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardInput = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        try {
            $process = [Diagnostics.Process]::Start($info)
        } catch {
            return $null
        }
        try {
            $process.StandardInput.Close()
            $out = $process.StandardOutput.ReadToEndAsync()
            $err = $process.StandardError.ReadToEndAsync()
            $process.WaitForExit()
            $null = $err.Result
            [pscustomobject] @{ Code = $process.ExitCode; Output = $out.Result }
        } finally {
            $process.Dispose()
        }
    }

    # Runs `noos stop` or `noos start` hidden, in this environment, and returns its exit code
    # as Invoke-Program does, with no output. It goes through ShellExecute, which hands the
    # program none of PowerShell's handles: CreateProcess would hand it every handle PowerShell
    # may pass on, such as the pipes its own output goes to when redirected, and the node that
    # `noos start` leaves running would hold those open, so whatever reads them would wait for
    # it to exit.
    function Invoke-Hidden([string] $Path, [string] $Argument) {
        $info = New-Object System.Diagnostics.ProcessStartInfo
        $info.FileName = $Path
        $info.Arguments = $Argument
        $info.UseShellExecute = $true
        $info.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
        try {
            $process = [Diagnostics.Process]::Start($info)
        } catch {
            return $null
        }
        try {
            $process.WaitForExit()
            [pscustomobject] @{ Code = $process.ExitCode; Output = '' }
        } finally {
            $process.Dispose()
        }
    }

    function Test-Ran($Run) {
        $null -ne $Run -and $Run.Code -eq 0
    }

    # The HTTP status a failed web request got, or 0 when it got none.
    function Get-StatusCode($ErrorRecord) {
        try {
            [int] $ErrorRecord.Exception.Response.StatusCode
        } catch {
            0
        }
    }

    # Whether one of the PATH values holds $Folder: an entry that, with its variables expanded
    # and written the same way, is the same folder, ignoring case.
    function Test-InPath([string] $Folder, [object[]] $Values) {
        foreach ($value in $Values) {
            if (-not $value) {
                continue
            }
            foreach ($entry in ([string] $value).Split(';')) {
                $expanded = [Environment]::ExpandEnvironmentVariables($entry).Trim().Trim('"')
                if ($expanded -notmatch '\A([A-Za-z]:[\\/]|[\\/]{2})') {
                    continue
                }
                $resolved = Resolve-Folder $expanded
                if ($resolved -and
                    [string]::Equals($resolved, $Folder, [StringComparison]::OrdinalIgnoreCase)) {
                    return $true
                }
            }
        }
        $false
    }

    # The Path value of a registry key as it is stored, with its variables unexpanded, or $null.
    function Get-PathValue([string] $Key) {
        try {
            (Get-Item -LiteralPath $Key).GetValue('Path', $null, 'DoNotExpandEnvironmentNames')
        } catch {
            $null
        }
    }

    # Tells running programs, such as Explorer, that the user's environment changed, so the
    # terminals they open next get the new PATH.
    function Send-EnvironmentChange {
        try {
            if (-not ('NoosInstall.Native' -as [type])) {
                Add-Type -Namespace NoosInstall -Name Native -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint msg, UIntPtr wParam,
    string lParam, uint flags, uint timeout, out UIntPtr result);
'@
            }
            $result = [UIntPtr]::Zero
            # HWND_BROADCAST, WM_SETTINGCHANGE, SMTO_ABORTIFHUNG.
            $null = [NoosInstall.Native]::SendMessageTimeout(
                [IntPtr] 0xffff, 0x1a, [UIntPtr]::Zero, 'Environment', 2, 5000, [ref] $result)
        } catch {
        }
    }

    function Install-Noos {
        # 1. The platform, then each variable, in order.
        if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
            Fail 'install.ps1 is for Windows. On Linux and macOS, use install.sh'
        }

        $version = $env:NOOS_VERSION
        if ($version -and $version -cnotmatch '\Av[0-9]+\.[0-9]+\.[0-9]+\z') {
            Fail "NOOS_VERSION is '$version'; it takes a release tag such as v1.2.3"
        }

        $dryRun = $env:NOOS_DRY_RUN
        if ($dryRun -and $dryRun -cne '1') {
            Fail "NOOS_DRY_RUN is '$dryRun'; set it to 1 for a dry run"
        }

        $archive = $env:NOOS_TEST_ARCHIVE
        if ($archive -and ($archive -split '[\\/]')[-1] -ne $Zip) {
            Fail "NOOS_TEST_ARCHIVE is '$archive'; it takes a path to $Zip"
        }

        if ($env:NOOS_INSTALL_DIR) {
            $given = $env:NOOS_INSTALL_DIR
        } elseif ($env:LOCALAPPDATA) {
            $given = $env:LOCALAPPDATA.TrimEnd('\') + '\Programs\noos'
        } else {
            Fail 'LOCALAPPDATA is not set; set NOOS_INSTALL_DIR'
        }
        # A path Windows can't have is shown as it was given, and fails once it is created.
        $folder = Resolve-Folder $given
        if ($folder) {
            $exe = Join-Exe $folder
        } else {
            $exe = Join-Exe $given
        }

        # 2. The release, and that it has both assets.
        if ($archive) {
            $tag = '(from the local archive)'
        } else {
            # Windows PowerShell 5.1 may not offer TLS 1.2 by itself, which GitHub requires.
            $tls12 = [Net.SecurityProtocolType]::Tls12
            if (([Net.ServicePointManager]::SecurityProtocol -band $tls12) -ne $tls12) {
                [Net.ServicePointManager]::SecurityProtocol =
                    [Net.ServicePointManager]::SecurityProtocol -bor $tls12
            }
            $headers = @{
                'Accept'               = 'application/vnd.github+json'
                'X-GitHub-Api-Version' = '2022-11-28'
            }
            if ($version) {
                $url = "https://api.github.com/repos/$Repo/releases/tags/$version"
            } else {
                $url = "https://api.github.com/repos/$Repo/releases/latest"
            }
            $release = $null
            $status = -1
            try {
                $release = Invoke-RestMethod -Uri $url -Headers $headers -UseBasicParsing
                $tag = [string] $release.tag_name
            } catch {
                $status = Get-StatusCode $_
            }
            if ($status -ne -1 -or -not $tag) {
                if (-not $version) {
                    Fail "could not find the latest release of $Repo"
                }
                if ($status -eq 404) {
                    Fail "release $version of $Repo does not exist"
                }
                Fail "could not look up release $version of $Repo"
            }
            $names = @($release.assets | ForEach-Object { [string] $_.name })
            foreach ($asset in $Zip, $Sha) {
                if ($names -cnotcontains $asset) {
                    Fail "release $tag of $Repo has no $asset"
                }
            }
        }
        $download = "https://github.com/$Repo/releases/download/$tag"

        # 3. A dry run stops here.
        if ($dryRun) {
            Say 'dry run: nothing is downloaded or changed'
            Say "  target: $Target"
            Say "  version: $tag"
            Say "  download: $download/$Zip"
            Say "  install: $exe"
            return
        }

        # 4. The zip and its .sha256, checked and unpacked in a folder of their own.
        Say "downloading noos $tag for $Target"
        $temp = [IO.Path]::Combine([IO.Path]::GetTempPath(), "noos-install-$([guid]::NewGuid())")
        $null = [IO.Directory]::CreateDirectory($temp)
        $Left.Temp = $temp
        $zipPath = Join-Path $temp $Zip
        $shaPath = Join-Path $temp $Sha

        if ($archive) {
            foreach ($file in @(@($archive, $zipPath), @("$archive.sha256", $shaPath))) {
                $copied = $false
                try {
                    $from = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath(
                        $file[0])
                    [IO.File]::Copy($from, $file[1])
                    $copied = $true
                } catch {
                }
                if (-not $copied) {
                    Fail "could not read $($file[0])"
                }
            }
        } else {
            foreach ($asset in $Zip, $Sha) {
                $downloaded = $false
                try {
                    Invoke-WebRequest -Uri "$download/$asset" -OutFile (Join-Path $temp $asset) `
                        -UseBasicParsing
                    $downloaded = [IO.File]::Exists((Join-Path $temp $asset))
                } catch {
                }
                if (-not $downloaded) {
                    Fail "could not download $asset from release $tag"
                }
            }
        }

        $expected = ''
        try {
            $expected = [IO.File]::ReadAllText($shaPath)
        } catch {
        }
        if ($expected.Length -lt 64 -or $expected.Substring(0, 64) -notmatch '\A[0-9A-Fa-f]{64}\z') {
            Fail "$Sha holds no sha256"
        }
        $expected = $expected.Substring(0, 64)
        $hasher = [Security.Cryptography.SHA256]::Create()
        $stream = [IO.File]::OpenRead($zipPath)
        try {
            $actual = -join ($hasher.ComputeHash($stream) | ForEach-Object { $_.ToString('x2') })
        } finally {
            $stream.Dispose()
            $hasher.Dispose()
        }
        if ($actual -ne $expected) {
            Fail "checksum mismatch for ${Zip}: expected $expected, got $actual. Nothing was installed."
        }

        $unpacked = Join-Path $temp 'unpacked'
        $unzipped = $false
        try {
            Add-Type -AssemblyName System.IO.Compression.FileSystem
            [IO.Compression.ZipFile]::ExtractToDirectory($zipPath, $unpacked)
            $unzipped = $true
        } catch {
        }
        if (-not $unzipped) {
            Fail "could not unpack $Zip"
        }
        $new = Join-Path (Join-Path $unpacked $Name) 'noos.exe'
        if (-not [IO.File]::Exists($new)) {
            Fail "$Zip holds no $Name\noos.exe"
        }
        $ran = Invoke-Program $new '--version'
        if (-not (Test-Ran $ran)) {
            Fail 'the downloaded noos does not run on this machine'
        }
        $newVersion = ($ran.Output.Trim() -split '\s+')[-1]

        # 5. The install folder, created if needed, with the new noos.exe copied in beside the
        # old one: the copy is what shows the folder can be written to.
        if (-not $folder) {
            Fail "could not install $exe"
        }
        $staged = Join-Path $folder ".noos-$([guid]::NewGuid()).exe"
        $ready = $false
        try {
            $missing = @()
            $parent = $folder
            while ($parent -and -not [IO.Directory]::Exists($parent)) {
                $missing = @($parent) + $missing
                $parent = [IO.Path]::GetDirectoryName($parent)
            }
            foreach ($dir in $missing) {
                $null = [IO.Directory]::CreateDirectory($dir)
                $Left.Created = @($dir) + $Left.Created
            }
            if (-not [IO.Directory]::Exists($exe)) {
                [IO.File]::Copy($new, $staged)
                $Left.Staged = $staged
                $ready = $true
            }
        } catch {
        }
        if (-not $ready) {
            Fail "could not install $exe"
        }

        # 6. The node running on the old noos.exe stopped, and noos.exe replaced. The old one
        # is renamed out of the way first, so it can be put back.
        $running = $false
        if ([IO.File]::Exists($exe)) {
            $status = Invoke-Program $exe 'status'
            $running = (Test-Ran $status) -and $status.Output.Trim() -ceq 'running'
        }
        if ($running -and -not (Test-Ran (Invoke-Hidden $exe 'stop'))) {
            Fail 'could not stop the running node. Nothing was installed.'
        }

        $old = $null
        $replaced = $false
        try {
            if ([IO.File]::Exists($exe)) {
                $old = Join-Path $folder ".noos-old-$([guid]::NewGuid()).exe"
                [IO.File]::Move($exe, $old)
            }
            [IO.File]::Move($staged, $exe)
            $replaced = $true
        } catch {
        }
        if (-not $replaced) {
            if ($old) {
                try {
                    [IO.File]::Move($old, $exe)
                } catch {
                }
            }
            if (-not $running) {
                Fail "could not install $exe"
            }
            if (Test-Ran (Invoke-Hidden $exe 'start')) {
                Fail "could not install $exe. The node was restarted on the old noos"
            }
            Fail "could not install $exe, and the node did not start again. Start it with: noos start"
        }
        $Left.Staged = $null
        $Left.Created = @()
        # Old copies, this one and any an earlier install couldn't remove because a program
        # still ran from them.
        foreach ($leftover in [IO.Directory]::GetFiles($folder, '.noos-old-*.exe')) {
            try {
                [IO.File]::Delete($leftover)
            } catch {
            }
        }
        Say "installed noos $newVersion to $exe"

        # 7. The node started again, then the PATH.
        if ($running) {
            if (-not (Test-Ran (Invoke-Hidden $exe 'start'))) {
                Fail "installed noos $newVersion, but the node did not start again. Start it with: noos start"
            }
            Say "restarted the running node on noos $newVersion"
        }

        $user = Get-PathValue $UserKey
        if (Test-InPath $folder @($user, (Get-PathValue $MachineKey))) {
            return
        }
        if (-not $user) {
            $path = $folder
        } elseif ($user.EndsWith(';')) {
            $path = "$user$folder"
        } else {
            $path = "$user;$folder"
        }
        $written = $false
        try {
            if ($null -eq $user) {
                $null = New-Item -Path $UserKey -Force -ErrorAction SilentlyContinue
            }
            # An expandable string, as Windows keeps the user's PATH, so entries such as
            # %USERPROFILE%\bin keep working.
            Set-ItemProperty -LiteralPath $UserKey -Name Path -Value $path -Type ExpandString
            $written = $true
        } catch {
        }
        if (-not $written) {
            Fail "installed noos $newVersion, but could not add $folder to your PATH"
        }
        Send-EnvironmentChange
        if (-not $env:Path) {
            $env:Path = $folder
        } elseif ($env:Path.EndsWith(';')) {
            $env:Path = "$env:Path$folder"
        } else {
            $env:Path = "$env:Path;$folder"
        }
        Say "added $folder to your PATH"
    }

    $failed = $false
    try {
        Install-Noos
    } catch {
        $failed = $true
        if ($_.Exception.Message -ne $Stop) {
            Say "error: $($_.Exception.Message)"
        }
    } finally {
        foreach ($path in @($Left.Staged)) {
            if ($path) {
                try { [IO.File]::Delete($path) } catch { }
            }
        }
        foreach ($dir in $Left.Created) {
            try { [IO.Directory]::Delete($dir) } catch { }
        }
        if ($Left.Temp) {
            try { [IO.Directory]::Delete($Left.Temp, $true) } catch { }
        }
    }

    if ($failed) {
        $global:LASTEXITCODE = 1
        if ($AsFile) {
            exit 1
        }
    } else {
        $global:LASTEXITCODE = 0
        if ($AsFile) {
            exit 0
        }
    }
} ([bool] { }.File)
