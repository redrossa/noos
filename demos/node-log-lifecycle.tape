# A node's log, `node.log` in its data folder, says when the node started and why it stopped.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/node-log-lifecycle.tape

Output demos/node-log-lifecycle.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 560
Set TypingSpeed 35ms

# One node, "desktop", with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

# Starting the node in the background leaves its `started` line in its log.
Type "desktop start" Sleep 300ms Enter Sleep 1s
Type "cat $D/desktop/node.log" Sleep 300ms Enter Sleep 1s
# `noos stop` stops it, and the log says why after the node has shut down.
Type "desktop stop" Sleep 300ms Enter Sleep 1s
Type "cat $D/desktop/node.log" Sleep 300ms Enter Sleep 2s

Hide
Type `rm -rf "$D"` Enter
Sleep 1s