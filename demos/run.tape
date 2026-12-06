# Two nodes on this machine form a network. "forge" lets "laptop" run commands on it, and laptop
# runs some: their output, input and exit code are laptop's, and forge records each run.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/run.tape

Output demos/run.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 560
Set TypingSpeed 35ms

# Two nodes, "forge" and "laptop", each with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `forge() { NOOS_HOME="$D/forge" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `laptop join "$(forge invite)" && FORGE="$(forge net | awk '/^self/ { print $2 }')" && LAPTOP="$(laptop net | awk '/^self/ { print $2 }')"` Enter
Sleep 2s
Type `PS1='$ ' && clear` Enter
Show

Type `forge accept-runs add "$LAPTOP"` Sleep 300ms Enter Sleep 1s
Type "forge accept-runs" Sleep 300ms Enter Sleep 1500ms
Type `laptop run "$FORGE" -- uname -sm` Sleep 300ms Enter Sleep 1500ms
Type `echo "hello from laptop" | laptop run "$FORGE" -- tr a-z A-Z` Sleep 300ms Enter Sleep 1500ms
Type `laptop run "$FORGE" -- sh -c 'echo oops >&2; exit 3'; echo "exit $?"` Sleep 300ms Enter Sleep 1500ms
# The log without its second column, laptop's node ID, which is the same on every line.
Type `cut -d " " -f 1,3- "$D/forge/runs.log"` Sleep 300ms Enter Sleep 4s

Hide
Type `laptop stop; forge stop; rm -rf "$D"` Enter
Sleep 2s
