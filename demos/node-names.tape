# Node names, which commands take in place of the node ID.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/node-names.tape

Output demos/node-names.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 560
Set TypingSpeed 35ms

# Two nodes, each with its own data folder and a name of its own, on a local-only network:
# `noos name` gives one, `noos net` shows both, and `noos ping` takes the name.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "desktop start" Sleep 300ms Enter Sleep 1s
Type "desktop name tower" Sleep 300ms Enter Sleep 300ms
Type `laptop join "$(desktop invite)"` Sleep 300ms Enter Sleep 2s
Type "laptop name studio" Sleep 300ms Enter Sleep 2s
Type "laptop net" Sleep 300ms Enter Sleep 2s
Type "laptop ping tower" Sleep 300ms Enter Sleep 3s

Hide
Type `laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s