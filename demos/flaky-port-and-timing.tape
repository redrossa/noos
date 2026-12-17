# The Flaky workflow's own work on Linux, at this checkout's head: the four tests that failed
# by chance run by name, then the whole suite run 20 times — every test at once, the concurrent
# load the timing failures happened under — each run's output and status kept as the workflow's
# jobs keep theirs, then the workflow's own summary script over them, which names every test
# that failed in any run. The head's SHA shows which commit the runs are of. The workflow's
# macOS and Windows jobs need GitHub, which this recording can't reach.
#
# Record from the repo root:
#   mise x -- vhs demos/flaky-port-and-timing.tape

Output demos/flaky-port-and-timing.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 640
Set TypingSpeed 20ms

# Build the tests once off camera, as the workflow's jobs do, so the recording shows the runs.
Hide
Type `cargo test --workspace --locked --no-run 2>/dev/null; PS1='$ ' && clear` Enter
Wait+Line@30m /^\$ ?$/
Show

Type `git rev-parse HEAD` Enter
# The four tests that failed by chance, by name, at this head: each after the one before.
Type `cargo test -p noos-cli --test cli -- --exact tree_tcp::a_port_in_use_fails_a_start_in_the_background tree_tcp::a_port_in_use_fails_a_start_in_the_foreground 2>/dev/null | grep '^test '` Sleep 300ms Enter
Wait+Screen@10m /tree_tcp::a_port_in_use_fails_a_start_in_the_foreground \.\.\. ok/
Type `cargo test -p noos-node --test node -- --exact key_exchange::a_restarted_node_hears_at_once_that_a_member_on_0_1_12_does_not_expose network::a_join_is_not_held_up_by_a_member_that_is_not_running 2>/dev/null | grep '^test '` Sleep 300ms Enter
Wait+Screen@10m /a_join_is_not_held_up_by_a_member_that_is_not_running \.\.\. ok/
# The suite 20 times, each run's output and status kept, as the workflow's jobs keep theirs.
Type `D=$(mktemp -d)` Enter
Type `for i in $(seq 1 20); do cargo test --workspace --locked >"$D/run-$i.log" 2>&1; status=$?; echo "$status" >"$D/run-$i.status"; echo "run $i of 20: exit $status"; done` Sleep 300ms Enter
# Each run is the whole suite; wait for the last one to finish.
Wait+Screen@150m /run 20 of 20: exit 0/
# The workflow's summary over the runs: the job summary of a run in which nothing failed.
Type `sh scripts/flaky-summary.sh "$D"` Enter
Wait+Screen@5m /No test failed in 20 runs/
Sleep 4s