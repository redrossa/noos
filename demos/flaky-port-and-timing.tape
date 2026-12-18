# The four tests that failed by chance, by their exact names, run 20 times in the gate
# container, each run's count of passed tests shown: every run passes all four. Then the whole
# suite 20 times in the same container, off camera, and the four tests' results in each of
# those runs: they pass under the whole suite's load on Linux too. Last, the Flaky workflow's
# run with 20 runs of the last commit that changed anything outside demos/, so of the same code
# as this head, on Linux, macOS and Windows: its jobs' conclusions, read from GitHub's public
# API. A job succeeds only when no test failed in any of its 20 runs.
#
# The whole-suite runs take over an hour, all of it off camera. Start the Flaky run first, once
# that commit is pushed:
#   gh workflow run flaky.yml -f sha=<its full hash> -f runs=20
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

# The whole suite 20 times, off camera, each run's output kept in a temporary directory.
Hide
Type `L=$(mktemp -d); for i in $(seq 1 20); do gate cargo test --workspace --locked >$L/$i.log 2>&1; done; clear` Enter
Wait+Line@240m /^\$ ?$/
Show

Type `for i in $(seq 1 20); do echo "suite run $i: $(grep -cE "^test ($(echo $T | tr ' ' '|')) \.\.\. ok$" $L/$i.log) of 4 passed, $(grep -c ' \.\.\. FAILED$' $L/$i.log) tests failed in all"; done` Sleep 300ms Enter
Wait+Screen@1m /suite run 20: /
Sleep 4s

Hide
Type `rm -r $L; clear` Enter
Wait+Line@1m /^\$ ?$/
Show

# The Flaky run of the same code: only demos/ changed since the commit it tested.
Type `C=$(git log -1 --format=%H -- . ':!demos'); echo $C; git diff --stat $C HEAD` Sleep 300ms Enter Sleep 2s
Type `python3 demos/flaky-run.py $C 20` Sleep 300ms Enter
Wait+Screen@360m /flaky \(windows\)|no Flaky run/
Sleep 5s
