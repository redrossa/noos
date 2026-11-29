# A leftover file at the socket path is no node: the commands say so, and starting replaces it.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/stale-socket.tape

Output demos/stale-socket.gif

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

# A node that crashed left a file where its socket goes.
Type `mkdir -m 700 "$D/desktop" && touch "$D/desktop/noos.sock"` Sleep 300ms Enter Sleep 1s
Type "desktop net; echo exit $?" Sleep 300ms Enter Sleep 1s
Type "desktop stop; echo exit $?" Sleep 300ms Enter Sleep 1s
Type "desktop start && desktop net" Sleep 300ms Enter Sleep 2s
Type `ls -l "$D/desktop/noos.sock"` Sleep 300ms Enter Sleep 3s

Hide
Type `desktop stop; rm -rf "$D"` Enter
Sleep 2s
