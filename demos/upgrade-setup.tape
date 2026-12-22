# Issue #267's upgrade setup reproduction, run three times by exact name: each run shows ok.
# Record from the repo root on macOS, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/upgrade-setup.tape

Output demos/upgrade-setup.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 640
Set TypingSpeed 20ms

# Build the test off camera, so the recording shows the runs alone.
Hide
Type `cargo test -p noos-cli --test dns_setup --no-run 2>/dev/null; PS1='$ ' && clear` Enter
Wait+Line@20m /^\$ ?$/
Type `upgrade() { cargo test -p noos-cli --test dns_setup --locked -- late_macos::setup_over_an_older_setup_returns_once_names_are_answered_though_macos_takes_its_removals_late --exact 2>/dev/null | grep -E '^test .*(\.\.\. ok|FAILED)|^test result'; }` Enter
Type `clear` Enter
Show

Type `for run in 1 2 3; do echo "run $run"; upgrade; done; echo "$((1 + 2)) runs done"` Sleep 300ms Enter
# Each run holds macOS's resolver for 30 seconds: wait for the last one to finish.
Wait+Screen@10m /3 runs done/
Sleep 4s
