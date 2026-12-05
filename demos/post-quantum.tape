# Two nodes on this machine form a network and ping each other over a connection whose keys
# were agreed with X25519MLKEM768, which `noos ping` says with `post-quantum`.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/post-quantum.tape

Output demos/post-quantum.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 640
Set TypingSpeed 35ms

# Two nodes, "desktop" and "laptop", each with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "noos ping --help | head -4" Sleep 300ms Enter Sleep 2s
Type "desktop start" Sleep 300ms Enter Sleep 1s
Type `laptop join "$(desktop invite)"` Sleep 300ms Enter Sleep 2s
Type `laptop ping "$(desktop net | awk '/^self/ { print $2 }')"` Sleep 300ms Enter Sleep 3s

Hide
Type `laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s
