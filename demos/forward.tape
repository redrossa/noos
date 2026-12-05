# Two nodes on this machine form a network. "forge" exposes an agent's Unix socket, and "laptop"
# forwards it to a local path, where a program talks to the agent as if it ran there.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/forward.tape

Output demos/forward.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 340
Set TypingSpeed 35ms

# Two nodes, "forge" and "laptop", each with its own data folder, on a local-only network, and an
# agent on forge that answers each connection with what it was sent.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)" && cd "$D"` Enter
Type `forge() { NOOS_HOME="$D/forge" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `python3 -c 'import socket,sys;s=socket.socket(socket.AF_UNIX);s.bind(sys.argv[1]);s.listen();[(c.sendall(b"forge agent got: "+c.recv(1024)),c.close()) for c in iter(lambda:s.accept()[0],None)]' agent.sock &` Enter
Type `laptop join "$(forge invite)" && FORGE="$(forge net | awk '/^self/ { print $2 }')"` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type "forge expose agent agent.sock" Sleep 300ms Enter Sleep 1s
Type "forge exposed" Sleep 300ms Enter Sleep 1500ms
Type `laptop forward "$FORGE:agent" laptop-agent.sock &` Sleep 300ms Enter Sleep 1500ms
Type "echo hello | nc -U laptop-agent.sock" Sleep 300ms Enter Sleep 3s

Hide
Type `kill %1 %2; laptop stop; forge stop; cd / && rm -rf "$D"` Enter
Sleep 2s
