# `noos --help` starts with the description, a blank line and the usage line, with no notes
# from noos's source code in between.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/help-text.tape

Output demos/help-text.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 640
Set TypingSpeed 35ms

Hide
Type `export PATH="$PWD/target/debug:$PATH"` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "noos --help" Sleep 300ms Enter Sleep 3s
