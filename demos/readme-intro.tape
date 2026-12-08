# The README's introduction says what noos does today and where it's heading: the text from
# the tagline to `## Getting started`.
#
# Record from the repo root:
#   mise x -- vhs demos/readme-intro.tape

Output demos/readme-intro.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 640
Set TypingSpeed 35ms

Hide
Type `PS1='$ ' && clear` Enter
Show

Type "sed -n '/^Private/,/^## Getting started/p' README.md" Sleep 300ms Enter Sleep 3s
