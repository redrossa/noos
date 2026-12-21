# The tests of noos-cli that left their node running in #257, and the tests of the fix, run with
# a count of the noos nodes running before and after: none is left once they pass.
#
# Record from the repo root, after building the cli tests and copying their binary to
# target/debug/cli, with noos and its test programs beside it, where the tests were built to
# find them (/target/debug), and the repo at /work, where they were built:
#   cargo build -p noos-cli --bins
#   cargo test -p noos-cli --test cli --no-run    # prints the binary's path; copy it
#   mise x -- vhs demos/test-node-leaks.tape

Output demos/test-node-leaks.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 760
Set TypingSpeed 20ms

Hide
Type `cd /work/crates/noos-cli && PS1='$ ' && clear` Enter
Type `nodes() { echo "$(ps -eo args | grep -c '^/target/debug/[n]oos start') noos nodes running"; }` Enter
Type `t=(leave::leaving_a_network_prints_nothing_and_the_member_stops_listing_this_node net_name::the_name_is_kept_across_restarts forward::closing_the_exposed_end_closes_the_local_end_after_its_bytes forward::closing_the_local_end_closes_the_exposed_end_after_its_bytes forward::the_node_of_a_forwarding_to_a_server_is_stopped_once_it_is_dropped test_nodes::the_node_of_destructured_two_nodes_is_stopped_once_they_are_dropped test_nodes::the_node_a_command_started_has_exited_once_its_noos_is_dropped)` Enter
Type `t+=(remove::a_removed_node_cannot_join_the_network_again remove::a_removed_node_still_lists_its_members_and_its_pings_are_refused remove::removing_a_member_prints_nothing_and_stops_listing_it remove::removing_a_member_twice_says_it_is_not_a_member remove::removing_a_node_that_is_not_a_member_says_so remove::removing_this_node_says_to_run_leave remove::the_other_members_learn_of_a_removal_within_10_seconds)` Enter
Type `clear` Enter
Show

Type "nodes" Sleep 300ms Enter Sleep 1s
Type `/target/debug/cli --exact "${t[@]}" 2>/dev/null | grep -E ' \.\.\. |test result'` Sleep 300ms Enter
Wait+Screen@5m /test result: /
Sleep 1s
Type "nodes" Sleep 300ms Enter Sleep 4s
