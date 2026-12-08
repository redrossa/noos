# The checks in docs/checks.md, run in a container with this checkout mounted read-only.
#
# Record from the repo root, after `docker compose build gate`:
#   mise x -- vhs demos/gate.tape

Output demos/gate.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 520
Set TypingSpeed 35ms

Hide
Type `PS1='$ ' && clear` Enter
Show

Type "docker compose run --rm gate 2>&1 | grep -E '^(== |checks:)'" Sleep 300ms Enter
# The checks take a minute or two: wait off camera for the summary.
Hide
Wait+Screen@10m /checks: \d+ passed/
Show
Sleep 3s

Type "git status --short | wc -l" Sleep 300ms Enter Sleep 2s
