# #220: the workspace turns on clippy's pedantic lints but the two left out, no source in
# noos-cli or noos-node turns a clippy lint off, and noos works as before: two nodes on this
# machine form a network, list it, and ping each other.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/pedantic-lints.tape

Output demos/pedantic-lints.gif

Set Shell "bash"
Set FontSize 18
Set Width 1300
Set Height 640
Set TypingSpeed 35ms

# Two nodes, "desktop" and "laptop", each with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

Type `grep -A6 '^\[workspace.lints.clippy\]' Cargo.toml | grep -v '^#'` Sleep 300ms Enter Sleep 2s
Type `grep -rnE '(allow|expect)\(clippy::' crates/noos-cli crates/noos-node --include='*.rs' | wc -l` Sleep 300ms Enter Sleep 2s
Type "desktop start" Sleep 300ms Enter Sleep 1s
Type `laptop join "$(desktop invite)"` Sleep 300ms Enter Sleep 2s
Type "laptop net" Sleep 300ms Enter Sleep 2s
Type `laptop ping "$(desktop net | awk '/^self/ { print $2 }')"` Sleep 300ms Enter Sleep 3s

Hide
Type `laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s
