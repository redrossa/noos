# The plan of the fake registry keys the Windows installer tests start with, checked off
# Windows: reg.exe makes each key by its full name, with its Path value as given, so the setup
# never lists the keys under HKCU\Software, where another case deleting its own key made
# checksum_matches_ignoring_case_and_what_follows_it fail by chance. The installer tests run
# beside it and pass. demos/windows-registry-keys.tape shows the Windows tests themselves.
#
# Record from the repo root:
#   mise x -- vhs demos/windows-registry-plan.tape
# Without a C compiler on the PATH, cargo runs in the gate container, in the build volume of
# GATE_PROJECT (default noos).

Output demos/windows-registry-plan.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 560
Set TypingSpeed 20ms

# Build the tests off camera, so the recording shows the run alone.
Hide
Type `command -v cc >/dev/null || cargo() { docker compose -p "${GATE_PROJECT:-noos}" run --rm -T gate cargo "$@" 2>/dev/null; }` Enter
Type `cargo test -p noos-cli --test cli --locked --no-run 2>/dev/null; PS1='$ ' && clear` Enter
Wait+Line@20m /^\$ ?$/
Show

Type `cargo test -p noos-cli --test cli --locked install:: 2>/dev/null | grep -E '^test (install::registry|result)'` Sleep 300ms Enter
Wait+Screen@10m /test result/
Sleep 4s
