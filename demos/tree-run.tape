# Two nodes on this machine form a network, and laptop runs commands through its 9P file tree:
# a JSON line written to run/new starts a run where noos chooses, and one written to a member's
# nodes/<NODE_ID>/run/new runs on that member. noos-test-9p, a 9P2000.L client the tests use, reads
# and writes the tree here; on Linux, `mount -t 9p -o trans=unix,version=9p2000.L` mounts it too.
#
# Record from the repo root, after `cargo build -p noos-cli --features test-stub`:
#   mise x -- vhs demos/tree-run.tape

Output demos/tree-run.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 900
Set TypingSpeed 35ms

# Two nodes, "desktop" and "laptop", each with its own data folder, on a local-only network, and
# desktop lets laptop run commands on it.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `laptop join "$(desktop invite)" && DESKTOP="$(desktop net | awk '/^self/ { print $2 }')"` Enter
Type `desktop accept-runs add "$(laptop net | awk '/^self/ { print $2 }')"` Enter
Type `fs() { noos-test-9p "$D/laptop/noos.9p" "$@"; }` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type "fs ls run" Sleep 300ms Enter Sleep 1500ms
Type `fs start run/new '{"command":["sh","-c","echo hello; exit 3"]}'` Sleep 300ms Enter Sleep 1500ms
Type "fs ls run/1" Sleep 300ms Enter Sleep 1500ms
Type "fs cat run/1/node run/1/stdout run/1/status" Sleep 300ms Enter Sleep 2500ms
Type `fs start "nodes/$DESKTOP/run/new" '{"command":["pwd"]}'` Sleep 300ms Enter Sleep 2s
Type `fs cat "nodes/$DESKTOP/run/1/node" "nodes/$DESKTOP/run/1/stdout" "nodes/$DESKTOP/run/1/status"` Sleep 300ms Enter Sleep 2500ms
Type `fs start run/new '{"command":["true"],"memory":"1024TiB"}'` Sleep 300ms Enter Sleep 3s

Hide
Type `laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s
