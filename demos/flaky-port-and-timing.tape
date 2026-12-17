# The four tests that failed by chance in the Flaky workflow's 20 runs of #186, run three
# times over: each run shows all four ok.
#
# Record from the repo root:
#   mise x -- vhs demos/flaky-port-and-timing.tape

Output demos/flaky-port-and-timing.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 640
Set TypingSpeed 20ms

# Build the tests off camera, so the recording shows the runs alone.
Hide
Type `cargo test -p noos-cli --test cli --no-run 2>/dev/null; cargo test -p noos-node --test node --no-run 2>/dev/null; PS1='$ ' && clear` Enter
Wait+Line@20m /^\$ ?$/
Type `cli() { cargo test -p noos-cli --test cli -- --exact "$@" 2>/dev/null | grep '^test '; }` Enter
Type `node() { cargo test -p noos-node --test node -- --exact "$@" 2>/dev/null | grep '^test '; }` Enter
Type `clear` Enter
Show

Type `for run in 1 2 3; do echo "run $run"; cli tree_tcp::a_port_in_use_fails_a_start_in_the_background tree_tcp::a_port_in_use_fails_a_start_in_the_foreground; node key_exchange::a_restarted_node_hears_at_once_that_a_member_on_0_1_12_does_not_expose network::a_join_is_not_held_up_by_a_member_that_is_not_running; done; echo "$((1 + 2)) runs done"` Sleep 300ms Enter
# Each run takes a while: wait for the last one to finish.
Wait+Screen@10m /3 runs done/
Sleep 4s