# #222: .jscpd.json makes the pinned jscpd look for duplicated Rust code under crates/ outside
# noos-sys and exit 1 when it finds any, it finds none in the repository and exits 0, and noos
# works as before: two nodes on this machine form a network and ping each other.
#
# Record from the repo root, after `cargo build -p noos-cli`, with jscpd from mise.toml:
#   mise x -- vhs demos/no-duplicated-code.tape

Output demos/no-duplicated-code.gif

Set Shell "bash"
Set FontSize 18
Set Width 1300
Set Height 800
Set TypingSpeed 35ms

Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `mkdir -p "$D/copy/crates/noos-cli/src" && cp .jscpd.json "$D/copy/"` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "cat .jscpd.json; echo" Sleep 300ms Enter Sleep 2s
# The same file twice under crates/ is duplicated code: jscpd exits 1.
Type `for f in a b; do cp crates/noos-node/src/frame.rs "$D/copy/crates/noos-cli/src/$f.rs"; done` Sleep 300ms Enter Sleep 300ms
Type `(cd "$D/copy" && jscpd --silent); echo "exit: $?"` Sleep 300ms Enter Sleep 3s
# The repository has none: jscpd exits 0.
Type `jscpd --silent; echo "exit: $?"` Sleep 300ms Enter Sleep 4s
Type "desktop start" Sleep 300ms Enter Sleep 1s
Type `laptop join "$(desktop invite)"` Sleep 300ms Enter Sleep 2s
Type `laptop ping "$(desktop net | awk '/^self/ { print $2 }')"` Sleep 300ms Enter Sleep 3s

Hide
Type `laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s
