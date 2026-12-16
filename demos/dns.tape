# Two nodes on this machine form a network. "forge" exposes a model server and "laptop" a notes
# server; with `laptop dns on`, laptop serves every name in the network on a loopback address of
# its own, so the program on laptop reaches the model server at one fixed address and port,
# however far away it runs, and `laptop dns` shows each name with its address, port, and whether
# the node listens there.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/dns.tape

Output demos/dns.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 600
Set TypingSpeed 35ms

# Two nodes, "forge" and "laptop", each with its own data folder, on a local-only network, and a
# model server on forge that answers on 127.0.0.1:18080.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)" && cd "$D"` Enter
Type `forge() { NOOS_HOME="$D/forge" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `mkdir api && echo '{"models":["forge-llm"]}' > api/tags` Enter
Type `python3 -m http.server 18080 --bind 127.0.0.1 >/dev/null 2>&1 &` Enter
Type `laptop join "$(forge invite)"` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type "forge expose model tcp:127.0.0.1:18080" Sleep 300ms Enter Sleep 2s
Type "laptop expose notes tcp:127.0.0.1:18081" Sleep 300ms Enter Sleep 2s
Type "laptop dns" Sleep 300ms Enter Sleep 1s
Type "laptop dns on" Sleep 300ms Enter Sleep 2s
Type "laptop dns" Sleep 300ms Enter Sleep 2s
Type "curl -s 127.77.0.1:18080/api/tags" Sleep 300ms Enter Sleep 3s

Hide
Type `kill %1; laptop stop; forge stop; cd / && rm -rf "$D"` Enter
Sleep 2s