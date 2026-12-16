# #161's steps: cargo-deny checks the advisories of noos's dependencies, and serde,
# serde_core and serde_derive, now at 1.0.230, are no longer reported as yanked, with
# nothing ignored in deny.toml.
#
# Record from the repo root:
#   mise x -- vhs demos/serde-yanked.tape

Output demos/serde-yanked.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 560
Set TypingSpeed 35ms

Hide
Type `PS1='$ ' && clear` Enter
Show

Type `grep -A1 -E '^name = "serde(_core|_derive)?"$' Cargo.lock` Sleep 300ms Enter Sleep 2s
Type `grep -nE '^(yanked|ignore)' deny.toml` Sleep 300ms Enter Sleep 2s
Type "mise x -- cargo deny check advisories" Sleep 300ms Enter
Wait+Screen@2m /advisories (ok|FAILED)/
Sleep 2s
Type "mise x -- cargo deny check" Sleep 300ms Enter
Wait+Screen@2m /sources (ok|FAILED)/
Sleep 3s
