# cargo-deny checks every dependency's advisories, licenses and sources, as one of the checks.
#
# Record from the repo root:
#   mise x -- vhs demos/dependencies.tape

Output demos/dependencies.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 520
Set TypingSpeed 35ms

Hide
Type `PS1='$ ' && clear` Enter
Show

# The check, as scripts/checks.sh runs it.
Type "grep -n 'cargo deny' scripts/checks.sh" Sleep 300ms Enter Sleep 2s
Type "cargo deny check" Sleep 300ms Enter
# It fetches the advisory database first: wait off camera for its summary.
Hide
Wait+Screen@5m /sources (ok|FAILED)/
Show
Sleep 1s
Type "echo $?" Sleep 300ms Enter Sleep 3s
