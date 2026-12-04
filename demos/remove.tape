# Three nodes on this machine form a network, and one removes a lost phone: every other member
# stops listing it, and the phone is refused.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/remove.tape

Output demos/remove.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 480
Set TypingSpeed 35ms

# Three nodes, "desktop", "laptop" and "phone", each with its own data folder, on a local-only
# network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }; phone() { NOOS_HOME="$D/phone" noos "$@"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

Type `laptop join "$(desktop invite)" && phone join "$(desktop invite)"` Sleep 300ms Enter Sleep 2s
Type "laptop net" Sleep 300ms Enter Sleep 2s
Type `PHONE="$(phone net | awk '/^self/ { print $2 }')"` Sleep 300ms Enter Sleep 500ms
Type `desktop remove "$PHONE"` Sleep 300ms Enter Sleep 3s
Type "laptop net" Sleep 300ms Enter Sleep 2s
Type `phone ping "$(desktop net | awk '/^self/ { print $2 }')"` Sleep 300ms Enter Sleep 3s

Hide
Type `phone stop; laptop stop; desktop stop; rm -rf "$D"` Enter
Sleep 2s
