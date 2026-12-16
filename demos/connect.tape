# Two nodes on this machine form a network. "forge" exposes an echo server it listens on a TCP port
# of its own, and "laptop" joins a program's standard input and output to it with `noos connect`,
# without a `noos forward` running in the background.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/connect.tape

Output demos/connect.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 340
Set TypingSpeed 35ms

# Two nodes, "forge" and "laptop", each with its own data folder, on a local-only network, and an
# echo server on forge that answers each connection with what it was sent.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)" && cd "$D"` Enter
Type `forge() { NOOS_HOME="$D/forge" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",19001));s.listen();[(c.sendall(b"echo got: "+c.recv(1024)+b"\n"),c.close()) for c in iter(lambda:s.accept()[0],None)]' &` Enter
Type `laptop join "$(forge invite)"` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type "forge expose echo tcp:127.0.0.1:19001" Sleep 300ms Enter Sleep 2s
Type "forge exposed" Sleep 300ms Enter Sleep 1500ms
Type `echo hello through noos | laptop connect echo` Sleep 300ms Enter Sleep 3s

Hide
Type `kill %1; laptop stop; forge stop; cd / && rm -rf "$D"` Enter
Sleep 2s