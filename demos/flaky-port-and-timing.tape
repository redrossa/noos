# The four tests that failed by chance, by their exact names, run 20 times in the gate
# container, each run's count of passed tests shown: every run passes all four. Then the Flaky
# workflow's run of this head with 20 runs, under the whole suite's load on Linux, macOS and
# Windows: its jobs' conclusions, read from GitHub's public API. A job succeeds only when no
# test failed in any of its 20 runs.
#
# Start that run first, once this head is pushed, and record after it (or while it runs: the
# wait for it is off camera):
#   gh workflow run flaky.yml -f sha=$(git rev-parse HEAD) -f runs=20
#
# Record from the repo root, in a shell that can run `docker compose` (see docs/checks.md):
#   mise x -- vhs demos/flaky-port-and-timing.tape

Output demos/flaky-port-and-timing.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 760
Set TypingSpeed 20ms

# Build the tests once off camera, so the recording shows the runs.
Hide
Type `T='tree_tcp::a_port_in_use_fails_a_start_in_the_background tree_tcp::a_port_in_use_fails_a_start_in_the_foreground key_exchange::a_restarted_node_hears_at_once_that_a_member_on_0_1_12_does_not_expose network::a_join_is_not_held_up_by_a_member_that_is_not_running'` Enter
Type `gate() { docker compose -p flaky-demo run --rm gate "$@"; }` Enter
Type `gate cargo test --workspace --locked --no-run >/dev/null 2>&1; PS1='$ ' && clear` Enter
Wait+Line@30m /^\$ ?$/
Show

Type `echo $T | tr ' ' '\n'` Sleep 300ms Enter Sleep 2s
Type `for i in $(seq 1 20); do echo "run $i: $(gate cargo test --workspace --locked -- --exact $T 2>&1 | grep -c ' \.\.\. ok$') of 4 passed"; done` Sleep 300ms Enter
Wait+Screen@30m /run 20: \d of 4 passed/
Sleep 3s

# The Flaky run of this head: wait off camera until it has completed, then show it.
Hide
Type `python3 demos/flaky-run.py "$(git rev-parse HEAD)" 20 >/dev/null; clear` Enter
Wait+Line@360m /^\$ ?$/
Show
Type `git rev-parse HEAD` Sleep 300ms Enter Sleep 1s
Type `python3 demos/flaky-run.py "$(git rev-parse HEAD)" 20` Sleep 300ms Enter
Wait+Screen@2m /flaky \(windows\)|no Flaky run/
Sleep 4s
