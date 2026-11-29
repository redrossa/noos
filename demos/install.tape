# install.sh with no GitHub login or token: a dry run, then an install of the latest release
# of redrossa/noos, downloaded with curl, and the installed noos run.
#
# The README's command pipes main's install.sh into sh; this pipes the checkout's, which is
# the same script once merged. It needs the network to reach GitHub.
#
# Record from the repo root:
#   mise x -- vhs demos/install.tape
#
# It installs into a temporary folder, with a node data folder of its own, both removed at
# the end.

Output demos/install.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 560
Set TypingSpeed 35ms

# No token, a temporary install folder first on the PATH, and a node data folder of its own.
Hide
Type `unset GITHUB_TOKEN GH_TOKEN; D="$(mktemp -d)"; export NOOS_INSTALL_DIR="$D/bin" NOOS_HOME="$D/home" PATH="$D/bin:$PATH"` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "cat install.sh | sh -s -- --dry-run" Sleep 300ms Enter Sleep 3s
Type "cat install.sh | sh" Sleep 300ms Enter Sleep 6s
Type "noos --version" Sleep 300ms Enter Sleep 3s

Hide
Type `rm -rf "$D"` Enter
Sleep 1s
