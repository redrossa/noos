# Two nodes on this machine form a network, and laptop serves its network as a 9P file tree on a
# loopback TCP address too, for clients that can't use a Unix socket, such as every client on
# Windows: NOOS_9P_ADDRESS. An attach there must name the token in 9p-token, which only laptop's
# user can read, and is new each time laptop starts. noos-test-9p, a 9P2000.L client the tests use,
# reads the tree here with it; on Linux, `mount -t 9p -o trans=tcp,port=5640,aname=<TOKEN>` mounts
# it too.
#
# Record from the repo root, after `cargo build -p noos-cli --features test-stub`:
#   mise x -- vhs demos/tree-tcp.tape

Output demos/tree-tcp.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 660
Set TypingSpeed 35ms

# Two nodes, "desktop" and "laptop", each with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `laptop join "$(desktop invite)" && laptop stop && DESKTOP="$(desktop net | awk '/^self/ { print $2 }')"` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type "NOOS_9P_ADDRESS=127.0.0.1:5640 laptop start" Sleep 300ms Enter Sleep 1500ms
Type `ls -l "$D/laptop/9p-token"` Sleep 300ms Enter Sleep 1500ms
Type `fs() { noos-test-9p 127.0.0.1:5640 "$D/laptop/9p-token" "$@"; }` Sleep 300ms Enter Sleep 500ms
Type "fs ls" Sleep 300ms Enter Sleep 1500ms
Type "fs cat version self network" Sleep 300ms Enter Sleep 2s
Type `fs cat "nodes/$DESKTOP/ping"` Sleep 300ms Enter Sleep 2s
Type `echo wrong > "$D/wrong" && noos-test-9p 127.0.0.1:5640 "$D/wrong" ls` Sleep 300ms Enter Sleep 2s
Type "NOOS_9P_ADDRESS=0.0.0.0:5640 desktop start" Sleep 300ms Enter Sleep 4s

Hide
Type `laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s
