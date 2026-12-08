# #133's steps: cargo-deny checks the advisories of noos's dependencies, and serde_json's
# RUSTSEC-2026-0649 and RUSTSEC-2026-0650 no longer fail it, with neither ignored.
#
# Record from the repo root:
#   mise x -- vhs demos/serde-json-advisories.tape

Output demos/serde-json-advisories.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 520
Set TypingSpeed 35ms

Hide
Type `PS1='$ ' && clear` Enter
Show

Type `grep -A1 '^name = "serde_json"' Cargo.lock` Sleep 300ms Enter Sleep 2s
Type `grep -n '^ignore' deny.toml` Sleep 300ms Enter Sleep 2s
Type "mise x -- cargo deny check advisories" Sleep 300ms Enter
Wait+Screen@2m /advisories (ok|FAILED)/
Sleep 2s
Type "mise x -- cargo deny check" Sleep 300ms Enter
Wait+Screen@2m /sources (ok|FAILED)/
Sleep 3s
