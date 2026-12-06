# Issue #106's steps: run the test that was flaky until it fails. Each run now passes, along with
# the test that shows waiting for `noos forward` to listen leaves no connection unused.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/forward-wait.tape

Output demos/forward-wait.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 560
Set TypingSpeed 35ms

# Build the tests off camera, so each run shows only its result.
Hide
Type `mise x -- cargo test --locked -p noos-cli --test cli --no-run 2>/dev/null` Enter
Wait@10m
Type `PS1='$ ' && clear` Enter
Show

Type `for run in 1 2 3; do mise x -- cargo test -q --locked -p noos-cli --test cli services::forward_by_name_starts_before_any_node_exposes_the_name 2>&1 | grep '^test result'; done` Sleep 300ms Enter
Wait@2m /^\$$/
Sleep 1s
Type `mise x -- cargo test --locked -p noos-cli --test cli tcp::waiting_for_a_listener 2>&1 | grep -E '^test (tcp|result)'` Sleep 300ms Enter
Wait@2m /^\$$/
Sleep 3s
