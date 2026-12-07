# Two nodes on this machine form a network, and "forge" lets "laptop" run commands on it. Laptop
# runs one in a copy of its project folder on forge: the copy leaves out what .noosignore matches,
# and the file the command writes there comes back to the project.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/run-here.tape

Output demos/run-here.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 600
Set TypingSpeed 35ms

# Two nodes, "forge" and "laptop", each with its own data folder, on a local-only network, and a
# project folder on laptop.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `forge() { NOOS_HOME="$D/forge" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `laptop join "$(forge invite)" && FORGE="$(forge net | awk '/^self/ { print $2 }')" && LAPTOP="$(laptop net | awk '/^self/ { print $2 }')"` Enter
Type `forge accept-runs add "$LAPTOP"` Enter
Type `mkdir "$D/project" && cd "$D/project" && echo 'hello from laptop' > notes.txt && echo '*.log' > .noosignore && echo 'local only' > debug.log` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type "ls -A" Sleep 300ms Enter Sleep 1500ms
Type `laptop run "$FORGE" --here -- sh -c 'ls -A; tr a-z A-Z < notes.txt > shout.txt'` Sleep 300ms Enter Sleep 2s
Type "ls -A && cat shout.txt" Sleep 300ms Enter Sleep 4s

Hide
Type `cd / && laptop stop; forge stop; rm -rf "$D"` Enter
Sleep 2s
