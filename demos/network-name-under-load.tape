# The test that failed by chance in #260, run three times over, beside the
# test of its cause: B joins another network while no network-name exchange brings B its name,
# and still has it, because the join's acceptance carries it. Each run shows all three ok.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/network-name-under-load.tape

Output demos/network-name-under-load.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 560
Set TypingSpeed 20ms

# Build the tests off camera, so the recording shows the runs alone.
Hide
Type `for t in node load; do cargo test -p noos-node --test $t --no-run 2>/dev/null; done; PS1='$ ' && clear` Enter
Wait+Line@20m /^\$ ?$/
Type `node() { cargo test -p noos-node --test node -- --exact "$@" 2>/dev/null | grep ' \.\.\. '; }` Enter
Type `load() { cargo test -p noos-node --test load -- --exact "$@" 2>/dev/null | grep ' \.\.\. '; }` Enter
Type `joins=a_node_that_joins_another_network_takes_its_name` Enter
Type `clear` Enter
Show

Type `for run in 1 2 3; do echo "run $run"; node network_name::${joins}_when_no_exchange_brings_it network_name::$joins; load under_load::$joins; done; echo "$((1 + 2)) runs done"` Sleep 300ms Enter
# Each run takes a while: wait for the last one to finish.
Wait+Screen@10m /3 runs done/
Sleep 4s
