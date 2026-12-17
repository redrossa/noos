# The three services tests that failed by chance on a slow runner, run three times over with
# the rest of the services and connect tests beside them, 8 tests at once: each run shows all
# three ok.
#
# Record from the repo root:
#   mise x -- vhs demos/services-membership-tests.tape
#
# It builds the CLI tests off camera with cargo, unless CLI names a test binary built already.

Output demos/services-membership-tests.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 640
Set TypingSpeed 20ms

# Build the tests off camera, so the recording shows the runs alone.
Hide
Type `: "${CLI:=$(cargo test -p noos-cli --test cli --no-run --message-format=json 2>/dev/null | grep -o '"executable":"[^"]*/cli-[^"]*"' | cut -d'"' -f4)}"; PS1='$ ' && clear` Enter
Wait+Line@20m /^\$ ?$/
Type `three='^test (connect::by_name_tries_each_previous_release_member_in_turn|services::forward_by_name_tries_each_previous_release_member_in_turn|services::a_member_that_leaves_is_no_longer_listed) '` Enter
Type `cli() { "$CLI" services:: connect:: --test-threads=8 2>/dev/null | grep -E "$three"; }` Enter
Type `clear` Enter
Show

Type `for run in 1 2 3; do echo "run $run"; cli; done; echo "$((1 + 2)) runs done"` Sleep 300ms Enter
# Each run takes a while: wait for the last one to finish.
Wait+Screen@10m /3 runs done/
Sleep 4s
