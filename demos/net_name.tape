# Two nodes on this machine form a network, and every member shares its name.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/net_name.tape

Output demos/net_name.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 560
Set TypingSpeed 35ms

# Two nodes, "desktop" and "laptop", each with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "desktop start" Sleep 300ms Enter Sleep 1s
Type `laptop join "$(desktop invite)"` Sleep 300ms Enter Sleep 3s

# The network has no name until a member gives one, and `noos net name` prints nothing.
Type "desktop net name" Sleep 300ms Enter Sleep 1s

# Any member may name it: desktop names the network, and `noos net name` prints the name.
Type "desktop net name reno" Sleep 300ms Enter Sleep 3s
Type "desktop net name" Sleep 300ms Enter Sleep 1s

# Every member knows it: laptop, which desktop named it, prints the name too.
Type "laptop net name" Sleep 300ms Enter Sleep 1s

# And any member may change it: laptop renames the network, and `noos net` ends its network row
# with the new name.
Type "laptop net name basalt" Sleep 300ms Enter Sleep 3s
Type "desktop net" Sleep 300ms Enter Sleep 1s

Hide
Type `laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s