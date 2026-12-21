# On a Mac with `noos dns setup`, ordinary hostname lookups stay fast and mDNSResponder stays
# idle: the setup adds no 127.77.0.x addresses to lo0, a service `next` is still reached by name,
# and a setup address no name uses refuses connections at once. It needs a Mac, and `sudo` there
# that doesn't ask for a password, since VHS can't type one.
#
# Record from the repo root on macOS, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/macos-dns-lookups.tape

Output demos/macos-dns-lookups.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 760
Set TypingSpeed 25ms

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

Type "desktop dns setup" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 1s
Type "curl http://next.reno.noos:3000/" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 1s
Type "ifconfig lo0 | grep -c 'inet 127.77.0.'" Sleep 300ms Enter Wait@10s /^\$\s*$/ Sleep 1s
Type "curl -sS http://127.77.0.200:3000/" Sleep 300ms Enter Wait@10s /^\$\s*$/ Sleep 1s
Type "sudo dscacheutil -flushcache; time dscacheutil -q host -a name github.com" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "top -l 3 -s 2 -o cpu | grep -E 'mDNSResponder +[0-9]' | tail -1 | awk '{print $2, $3}'" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "desktop dns remove" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 3s

Hide
Type `kill %1; laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s
