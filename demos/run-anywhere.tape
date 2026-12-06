# Two nodes on this machine form a network, and "forge" lets "laptop" run commands on it. Laptop
# runs commands without naming a node: one it has room for runs right there, in the project folder,
# one that needs more memory than laptop has free runs on forge in a copy of the folder, whose
# changes come back, and one no node has room for is refused.
#
# Laptop's machine is a made-up one with 2 GiB free, through NOOS_TEST_ROOT, so the two nodes on
# this one machine have different room.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/run-anywhere.tape

Output demos/run-anywhere.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 640
Set TypingSpeed 35ms

# Two nodes, "forge" and "laptop", each with its own data folder, on a local-only network, and a
# project folder on laptop. Both nodes first measure their usage 10 seconds after they start.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `mkdir -p "$D/laptop-machine/proc" && printf 'MemTotal: 8388608 kB\nMemAvailable: 2097152 kB\n' > "$D/laptop-machine/proc/meminfo"` Enter
Type `forge() { NOOS_HOME="$D/forge" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" NOOS_TEST_ROOT="$D/laptop-machine" noos "$@"; }` Enter
Type `laptop join "$(forge invite)" && LAPTOP="$(laptop net | awk '/^self/ { print $2 }')"` Enter
Type `forge accept-runs add "$LAPTOP"` Enter
Type `mkdir "$D/project" && cd "$D/project" && echo 'hello from laptop' > notes.txt` Enter
Sleep 16s
Type `PS1='$ ' && clear` Enter
Show

Type "laptop resources | grep -E '^[0-9a-f]|free  '" Sleep 300ms Enter Sleep 2s
Type "laptop run --memory 1GiB -- pwd" Sleep 300ms Enter Sleep 1500ms
Type `laptop run --memory 4GiB -- sh -c 'pwd; tr a-z A-Z < notes.txt > shout.txt'` Sleep 300ms Enter Sleep 2s
Type "ls && cat shout.txt" Sleep 300ms Enter Sleep 1500ms
Type "laptop run --memory 1024TiB -- pwd" Sleep 300ms Enter Sleep 4s

Hide
Type `cd / && laptop stop; forge stop; rm -rf "$D"` Enter
Sleep 2s
