# The test that failed by chance in #245, run five times over, beside the tests of what removes
# its cause: a member reads a node's older name after its newer one, and keeps the newer. Each run
# shows all six ok.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/cleared-name.tape

Output demos/cleared-name.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 1000
Set TypingSpeed 20ms

# Build the tests off camera, so the recording shows the runs alone.
Hide
Type `for t in "noos-cli --test cli" "noos-node --test node"; do cargo test -p $t --no-run 2>/dev/null; done; PS1='$ ' && clear` Enter
Wait+Line@20m /^\$ ?$/
Type `cli() { cargo test -p noos-cli --test cli -- --exact "$@" 2>/dev/null | grep ' \.\.\. '; }` Enter
Type `node() { cargo test -p noos-node --test node -- --exact "$@" 2>/dev/null | grep ' \.\.\. '; }` Enter
Type `older=names::a_cleared_name_outlasts_an_older; newer=names::a_new_name_outlasts_an_older` Enter
Type `clear` Enter
Show

Type `for run in 1 2 3 4 5; do echo "run $run"; cli name::net_shows_a_node_with_no_name_as_a_dash name::members_learn_a_name_and_its_changes_within_10_seconds; node ${older}_answer_that_arrives_after_it ${older}_name_that_arrives_after_it ${newer}_answer_that_arrives_after_it ${newer}_name_that_arrives_after_it; done; echo "$((2 + 3)) runs done"` Sleep 300ms Enter
# Each run takes a while: wait for the last one to finish.
Wait+Screen@10m /5 runs done/
Sleep 4s
