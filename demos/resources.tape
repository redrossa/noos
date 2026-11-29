# Two nodes on this machine form a network, and each lists the hardware of both.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/resources.tape

Output demos/resources.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 980
Set TypingSpeed 35ms

# Two nodes, "desktop" and "laptop", each with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "desktop start" Sleep 300ms Enter Sleep 1s
Type "desktop resources" Sleep 300ms Enter Sleep 2s
Type `laptop join "$(desktop invite)"` Sleep 300ms Enter Sleep 3s
Type "laptop resources" Sleep 300ms Enter Sleep 4s

Hide
Type `laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s
