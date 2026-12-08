# A node `noos start` started in the background keeps running when SIGTERM is sent to every
# process of the terminal's session, as a herdr pane does when it closes.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/start-term.tape

Output demos/start-term.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 560
Set TypingSpeed 35ms

# One node, "desktop", with its own data folder, on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `desktop() { NOOS_HOME="$D/desktop" noos "$@"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "desktop start" Sleep 300ms Enter Sleep 1s
Type "desktop status" Sleep 300ms Enter Sleep 1s
# This shell ignores SIGTERM, as an interactive shell does.
Type "pkill -TERM -s 0" Sleep 300ms Enter Sleep 2s
Type "desktop status" Sleep 300ms Enter Sleep 3s

Hide
Type `desktop stop; rm -rf "$D"` Enter
Sleep 2s
