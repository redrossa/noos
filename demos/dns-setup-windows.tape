# On Windows, `noos dns setup` sets the device up to reach the network's services by name, in
# any program: a service `next` exposed on a member at port 3000 is found by `Resolve-DnsName` and
# reached with `curl.exe` at `http://next.reno.noos:3000/`, not at another port, and `noos dns
# remove` undoes it all. It needs an elevated PowerShell, as on GitHub's Windows runners, and
# 127.0.0.1:53 free; from one that isn't elevated, both commands say they need administrator
# rights.
#
# Record on Windows, in PowerShell, from the repo root, with that build of noos on the PATH:
#   vhs demos/dns-setup-windows.tape
# from an elevated PowerShell, with 127.0.0.1:53 free.

Output demos/dns-setup-windows.gif

Set Shell "pwsh"
Set FontSize 18
Set Width 1400
Set Height 720
Set TypingSpeed 35ms

# Two nodes, "desktop" and "laptop", each with its own data folder, on a local-only network
# named `reno`, and a web server on 127.0.0.1:3000, exposed by the laptop as `next`. noos runs
# once first, off camera: Windows checks a program the first time it starts, which would
# otherwise be what the recording shows. The desktop's node is started off camera by a setup
# that is undone at once, so it runs as the user: from this elevated shell, `noos start` would
# run it as an administrator, which `noos dns setup` refuses to reuse.
Hide
Type `$env:NOOS_NETWORK = "local"; $env:NOOS_DNS_ADDRESS = ""; $D = New-Item -ItemType Directory (Join-Path $env:TEMP ([guid]::NewGuid()))` Enter
Wait@120s />\s*$/
Type `function desktop { $env:NOOS_HOME = "$D\desktop"; noos @args }; function laptop { $env:NOOS_HOME = "$D\laptop"; noos @args }` Enter
Wait@120s />\s*$/
Type `noos --version | Out-Null; desktop dns setup; desktop dns remove; laptop join (desktop invite); desktop net name reno` Enter
Wait@120s />\s*$/
Type `$web = Start-Job { $n = [char]13 + [char]10; $l = [Net.Sockets.TcpListener]::new([ipaddress]'127.0.0.1', 3000); $l.Start(); while ($true) { $c = $l.AcceptTcpClient(); $s = $c.GetStream(); $r = [IO.StreamReader]::new($s); while ($r.ReadLine()) {}; $b = [Text.Encoding]::ASCII.GetBytes("HTTP/1.1 200 OK$($n)Content-Length: 16$($n)Connection: close$($n)$($n)hello from next" + [char]10); $s.Write($b, 0, $b.Length); $c.Close() } }` Enter
Wait@120s />\s*$/
Type `laptop expose next tcp:127.0.0.1:3000; function prompt { "> " }; Clear-Host` Enter
Wait@120s /^>\s*$/
Sleep 3s
Show

# Each command is given until the prompt is back, up to 60 seconds: a first lookup of a name, and
# a node started as the user, take a while.
Type "desktop dns setup" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 3s
Type "desktop dns" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 2s
Type "Get-DnsClientNrptRule | Where-Object Namespace -eq '.noos' | Format-Table Namespace, NameServers" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 2s
Type "(Resolve-DnsName next.reno.noos).IPAddress" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 2s
Type "curl.exe http://next.reno.noos:3000/" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 2s
Type "# Windows reaches a service only on its own port, so port 80 is refused:" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 1s
Type "curl.exe http://next.reno.noos/" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 2s
Type "desktop dns remove" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 1s
Type "desktop dns" Sleep 300ms Enter Wait@60s /^>\s*$/ Sleep 3s

Hide
Type `Stop-Job $web; Remove-Job $web; laptop stop; desktop stop; Remove-Item -Recurse -Force $D` Enter
Sleep 10s
