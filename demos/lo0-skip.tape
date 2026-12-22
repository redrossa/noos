# On a Mac whose pf skips lo0, `noos dns setup` still reaches a service by name at the port it
# is exposed on. The setup adds the served setup address to lo0, and `noos dns remove` takes it
# away. It needs a Mac and `sudo` that doesn't ask for a password, since VHS can't type one.
#
# Record from the repo root on macOS:
#   mise x -- vhs demos/lo0-skip.tape

Output demos/lo0-skip.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 640
Set TypingSpeed 35ms

# Two nodes on a local-only network named `reno`, and a web server exposed as `next`.
Hide
Type `D="$(mktemp -d)"` Enter
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `desktop start && laptop join "$(desktop invite)" && desktop net name reno` Enter
Type `mkdir "$D/www" && echo 'hello from next' > "$D/www/index.html"` Enter
Type `(cd "$D/www" && exec python3 -m http.server 3000 --bind 127.0.0.1 >/dev/null 2>&1) &` Enter
Type `laptop expose next tcp:127.0.0.1:3000` Enter
Type `save_skip() { sudo pfctl -s Interfaces | awk '/\(skip\)[ \t]*$/ { sub(/[ \t]*\(skip\)[ \t]*$/, ""); print }' > "$D/skip"; }` Enter
Type `load_skip() { if [ -s "$1" ]; then awk 'BEGIN { printf "set skip on {" } { printf "%s%s", sep, $0; sep=" " } END { print " }" }' "$1" | sudo pfctl -q -O -f - 2>/dev/null; else printf '' | sudo pfctl -q -O -f - 2>/dev/null; fi; }` Enter
Type `wait_next() { i=0; until curl -fsS --max-time 2 http://next.reno.noos:3000/ >/dev/null 2>&1; do i=$((i+1)); [ "$i" -lt 10 ] || return 1; sleep 1; done; }` Enter
Type `save_skip && awk '/\(skip\)[ \t]*$/ { sub(/[ \t]*\(skip\)[ \t]*$/, ""); if ($0 != "lo0") print }' "$D/skip" > "$D/skip-lo0" && echo lo0 >> "$D/skip-lo0" && load_skip "$D/skip-lo0"` Enter
Type `PS1='$ ' && clear` Enter
Show

# pf now skips lo0; setup and the name's own port work without a redirect on lo0.
Type "sudo pfctl -s Interfaces -i lo0 -v" Sleep 300ms Enter Wait@10s /^\$\s*$/ Sleep 1s
Type "desktop dns setup" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "desktop dns" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "wait_next" Sleep 300ms Enter Wait@10s /^\$\s*$/ Sleep 1s
Type "curl http://next.reno.noos:3000/" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type "ifconfig lo0 | grep 'inet 127.77.0.1 '" Sleep 300ms Enter Wait@10s /^\$\s*$/ Sleep 1s

# Removal and restoring the previous pf options leave the Mac as it was.
Type "desktop dns remove" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s
Type `load_skip "$D/skip"` Sleep 300ms Enter Wait@10s /^\$\s*$/ Sleep 1s
Type "desktop dns" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s

Hide
Type `kill %1; laptop stop; desktop stop; load_skip "$D/skip"; rm -rf "$D"` Enter
Sleep 2s
