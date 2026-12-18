# On Linux, `noos dns setup` sets the device up to reach the network's services by name, at any
# port, in any program: a service `next` exposed on a member is reached with `curl` at
# `http://next.reno.noos/`, at its own port and at another, and `noos dns remove` undoes it all.
# It needs a Linux device with systemd-resolved running, `nft` installed, and `sudo` there that
# doesn't ask for a password, as on GitHub's Linux runners, since VHS can't type one.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/dns-setup.tape

Output demos/dns-setup.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 640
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
Type "desktop dns" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "curl http://next.reno.noos/" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "curl http://next.reno.noos:3000/" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "curl http://next.reno.noos:8080/" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "desktop dns remove" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 1s
Type "desktop dns" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 3s

Hide
Type `kill %1; laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s