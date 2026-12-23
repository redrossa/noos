# On Linux, `noos dns setup` makes noos's own network interface, noos0, with routes for the
# service addresses over IPv4 and IPv6, and no firewall rules. Each service's name resolves to
# one address of each, and a service `next` exposed on a member is reached by name with
# `curl -4` and `curl -6`, at any port. `noos dns remove` takes noos0 away again.
# It needs a Linux device with systemd-resolved running, /dev/net/tun, and `sudo` there that
# doesn't ask for a password, as on GitHub's Linux runners, since VHS can't type one.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/dns-interface.tape

Output demos/dns-interface.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 900
Set TypingSpeed 35ms

# Two nodes, "desktop" and "laptop", each with its own data folder, on a local-only network
# named `reno`, and a web server on the laptop, exposed as `next`.
Hide
Type `D="$(mktemp -d)"` Enter
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `desktop start && laptop join "$(desktop invite)" && desktop net name reno` Enter
Type `mkdir "$D/www" && echo 'hello from next' > "$D/www/index.html"` Enter
Type `(cd "$D/www" && exec python3 -m http.server 3000 --bind 127.0.0.1 >/dev/null 2>&1) &` Enter
Type `laptop expose next tcp:127.0.0.1:3000` Enter
Type `PS1='$ ' && clear` Enter
Show

# Each command is given until the prompt is back, up to 30 seconds: setup and removal ask `sudo`
# for the device's changes and wait for the system's resolver, and a first request for a name
# waits for its lookup.
Type "desktop dns setup" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 1s
Type "ip -br link show noos0; ip route | grep noos0; ip -6 route | grep noos0" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "desktop dns" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "resolvectl query next.reno.noos | head -2" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "curl -4 http://next.reno.noos/" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "curl -6 http://next.reno.noos:8080/" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "sudo nft list tables" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "desktop dns remove" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 1s
Type "ip link show noos0; desktop dns" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 3s

Hide
Type `kill %1; laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s
