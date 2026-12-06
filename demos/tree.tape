# Two nodes on this machine form a network, and laptop's network is read as files: laptop serves a
# 9P file tree on noos.9p in its data folder. noos-test-9p, a 9P2000.L client the tests use, reads
# it here; on Linux, `mount -t 9p -o trans=unix,version=9p2000.L` mounts it too.
#
# Record from the repo root, after `cargo build -p noos-cli --features test-stub`:
#   mise x -- vhs demos/tree.tape

Output demos/tree.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 880
Set TypingSpeed 35ms

# Two nodes, "desktop" and "laptop", each with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `laptop join "$(desktop invite)" && DESKTOP="$(desktop net | awk '/^self/ { print $2 }')"` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type `ls -l "$D/laptop/noos.9p"` Sleep 300ms Enter Sleep 1500ms
Type `fs() { noos-test-9p "$D/laptop/noos.9p" "$@"; }` Sleep 300ms Enter Sleep 500ms
Type "fs ls" Sleep 300ms Enter Sleep 1500ms
Type "fs cat version self network" Sleep 300ms Enter Sleep 2s
Type "fs ls nodes" Sleep 300ms Enter Sleep 1500ms
Type `fs ls "nodes/$DESKTOP"` Sleep 300ms Enter Sleep 1500ms
Type `fs cat "nodes/$DESKTOP/ping"` Sleep 300ms Enter Sleep 2s
Type `fs cat "nodes/$DESKTOP/resources"` Sleep 300ms Enter Sleep 4s

Hide
Type `laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s
