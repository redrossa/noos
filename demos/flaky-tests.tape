# The four tests that used to fail by chance, run three times over: each run shows all four ok.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/flaky-tests.tape

Output demos/flaky-tests.gif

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

Type `for run in 1 2 3; do echo "run $run"; cli smoke::every_command_exits_zero image::scripts::image_tags_refuse_a_tag_that_is_not_vxyz; node connections::a_ping_leaves_both_nodes_connected_to_each_other network::leave_removes_the_node_everywhere; done; echo "$((1 + 2)) runs done"` Sleep 300ms Enter
# Each run takes a while: wait for the last one to finish.
Wait+Screen@10m /3 runs done/
Sleep 4s
