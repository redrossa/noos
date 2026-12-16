# Two nodes on this machine form a network. "forge" exposes a server as "web", and then "laptop"
# exposes its own as "web" too, which takes the name over: every node now sends "web" to laptop,
# and forge no longer exposes it. `forge net` shows which node ID is which.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/takeover.tape

Output demos/takeover.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 600
Set TypingSpeed 35ms

# Two nodes, "forge" and "laptop", each with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `forge() { NOOS_HOME="$D/forge" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `laptop join "$(forge invite)" && forge name forge && laptop name laptop` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type "forge expose web tcp:127.0.0.1:8080" Sleep 300ms Enter Sleep 2s
Type "laptop services" Sleep 300ms Enter Sleep 1500ms
Type "laptop expose web tcp:127.0.0.1:3000" Sleep 300ms Enter Sleep 2s
Type "forge services" Sleep 300ms Enter Sleep 1500ms
Type "forge exposed" Sleep 300ms Enter Sleep 1500ms
Type "laptop exposed" Sleep 300ms Enter Sleep 1500ms
Type "forge net" Sleep 300ms Enter Sleep 4s

Hide
Type `laptop stop; forge stop; rm -rf "$D"` Enter
Sleep 2s
