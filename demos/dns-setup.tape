# On Linux, `noos dns setup` and `noos dns remove` are not supported yet: each refuses with
# `noos: noos dns <action> is not supported on this system yet`, exits 1, and changes nothing: no
# node is started, `sudo` is never run, and `noos dns` stays off. `noos dns --help` lists the two
# commands with the others. Setting a Mac up to reach the network's services by name is the happy
# path #172's tests check on macOS, which this platform can't show.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/dns-setup.tape

Output demos/dns-setup.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 640
Set TypingSpeed 35ms

Hide
Type `D="$(mktemp -d)"` Enter
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local NOOS_HOME="$D/noos"` Enter
Type `PS1='$ ' && clear` Enter
Show

# Each command is given until the prompt is back: `noos dns` starts a node first.

# `noos dns --help` lists `setup` and `remove` with the other commands.
Type "noos dns --help" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 2s

# Both refuse here, before anything else: no node is started and no `sudo` is run.
Type "noos dns setup; echo exit $?" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 1s
Type "noos dns remove; echo exit $?" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 1s

# Nothing changed: no node is running. `noos dns` starts a node of its own, as it does everywhere,
# and DNS is still off.
Type "noos status" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 1s
Type "noos dns" Sleep 300ms Enter Wait@30s /^\$\s*$/ Sleep 3s

Hide
Type `noos stop; rm -rf "$D"` Enter
Sleep 1s