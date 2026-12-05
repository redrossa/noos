# Two nodes on this machine form a network. "forge" exposes a model server that listens on a TCP
# port on loopback only, and "laptop" forwards it to a TCP port of its own, where a program reaches
# the model server as if it ran there.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/tcp-forward.tape

Output demos/tcp-forward.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 340
Set TypingSpeed 35ms

# Two nodes, "forge" and "laptop", each with its own data folder, on a local-only network, and a
# model server on forge that answers on 127.0.0.1:11434.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)" && cd "$D"` Enter
Type `forge() { NOOS_HOME="$D/forge" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `mkdir api && echo '{"models":["forge-llm"]}' > api/tags` Enter
Type `python3 -m http.server 11434 --bind 127.0.0.1 >/dev/null 2>&1 &` Enter
Type `laptop join "$(forge invite)" && FORGE="$(forge net | awk '/^self/ { print $2 }')"` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type "forge expose model tcp:127.0.0.1:11434" Sleep 300ms Enter Sleep 1s
Type "forge exposed" Sleep 300ms Enter Sleep 1500ms
Type `laptop forward "$FORGE:model" tcp:localhost:8080 &` Sleep 300ms Enter Sleep 1500ms
Type "curl -s localhost:8080/api/tags" Sleep 300ms Enter Sleep 3s

Hide
Type `kill %1 %2; laptop stop; forge stop; cd / && rm -rf "$D"` Enter
Sleep 2s
