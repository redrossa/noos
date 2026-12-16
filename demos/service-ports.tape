# Two nodes on this machine form a network. "forge" exposes a model server at a TCP address and
# "laptop" a notes server; laptop lists the services the network offers, each name with the port
# its node exposes it at. When forge exposes its server at another port, laptop sees the new
# port within seconds.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/service-ports.tape

Output demos/service-ports.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 600
Set TypingSpeed 35ms

# Two nodes, "forge" and "laptop", each with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `forge() { NOOS_HOME="$D/forge" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `laptop join "$(forge invite)"` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type "forge expose model tcp:127.0.0.1:11434" Sleep 300ms Enter Sleep 1s
Type "laptop expose notes tcp:127.0.0.1:8000" Sleep 300ms Enter Sleep 2s
Type "laptop services" Sleep 300ms Enter Sleep 2s
Type "forge expose model tcp:127.0.0.1:6789" Sleep 300ms Enter Sleep 2s
Type "laptop services" Sleep 300ms Enter Sleep 2s

Hide
Type `laptop stop; forge stop; rm -rf "$D"` Enter
Sleep 2s