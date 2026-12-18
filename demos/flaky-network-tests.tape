# The three tests that failed by chance in #193, run three times over at the commit tested, each
# beside the test of what removes its cause: each run shows all five ok. The last is noos-node's
# load test, which takes the network name test's join in 32 copies at once on two threads.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/flaky-network-tests.tape

Output demos/flaky-network-tests.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 860
Set TypingSpeed 20ms

# Build the tests off camera, so the recording shows the runs alone.
Hide
Type `for t in "noos-cli --test cli" "noos-node --test node" "noos-node --test load"; do cargo test -p $t --no-run 2>/dev/null; done; PS1='$ ' && clear` Enter
Wait+Line@20m /^\$ ?$/
Type `cli() { cargo test -p noos-cli --test cli -- --exact "$@" 2>/dev/null | grep ' \.\.\. '; }` Enter
Type `node() { cargo test -p noos-node --test node -- --exact "$@" 2>/dev/null | grep ' \.\.\. '; }` Enter
Type `load() { cargo test -p noos-node --test load -- --exact "$@" 2>/dev/null | grep ' \.\.\. '; }` Enter
Type `clear` Enter
Show

Type `git log -1 --format='testing %H'` Sleep 300ms Enter Sleep 1s
Type `for run in 1 2 3; do echo "run $run"; cli tcp::forward_listens_on_localhost_and_ipv6_loopback tcp::a_port_whose_probe_is_still_listening_elsewhere_is_not_given_out accept_runs::no_member_may_run_commands_until_one_is_added; node network_name::a_node_that_joins_another_network_takes_its_name; load under_load::a_node_that_joins_another_network_takes_its_name; done; echo "$((1 + 2)) runs done"` Sleep 300ms Enter
# Each run takes a while: wait for the last one to finish.
Wait+Screen@10m /3 runs done/
Sleep 4s
