# The three tests that failed by chance in #193, run three times over, each beside the test of
# what removes its cause: each run shows all five ok.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/flaky-network-tests.tape

Output demos/flaky-network-tests.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 800
Set TypingSpeed 20ms

# Build the tests off camera, so the recording shows the runs alone.
Hide
Type `cargo test -p noos-cli --test cli --no-run 2>/dev/null; cargo test -p noos-node --test node --no-run 2>/dev/null; PS1='$ ' && clear` Enter
Wait+Line@20m /^\$ ?$/
Type `cli() { cargo test -p noos-cli --test cli -- --exact "$@" 2>/dev/null | grep ' \.\.\. '; }` Enter
Type `node() { cargo test -p noos-node --test node -- --exact "$@" 2>/dev/null | grep ' \.\.\. '; }` Enter
Type `clear` Enter
Show

Type `for run in 1 2 3; do echo "run $run"; cli tcp::forward_listens_on_localhost_and_ipv6_loopback tcp::a_port_whose_probe_is_still_listening_elsewhere_is_not_given_out accept_runs::no_member_may_run_commands_until_one_is_added test_build::the_tests_build_every_dependency_optimized; node network_name::a_node_that_joins_another_network_takes_its_name; done; echo "$((1 + 2)) runs done"` Sleep 300ms Enter
# Each run takes a while: wait for the last one to finish.
Wait+Screen@10m /3 runs done/
Sleep 4s
