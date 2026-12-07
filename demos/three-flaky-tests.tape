# The three tests that used to fail by chance, run three times over with the whole node suite
# beside them, 8 tests at once: each run shows all three ok.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/three-flaky-tests.tape

Output demos/three-flaky-tests.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 640
Set TypingSpeed 20ms

# Build the tests off camera, so the recording shows the runs alone.
Hide
Type `cargo test -p noos-node --test node --no-run 2>/dev/null; PS1='$ ' && clear` Enter
Wait+Line@20m /^\$ ?$/
Type `three='^test (network::the_counter_survives_a_leave_and_a_restart|protocols::a_member_that_never_answers_costs_only_the_announcement_limit|remove::a_removal_survives_a_restart) '` Enter
Type `node() { cargo test -p noos-node --test node -- --test-threads=8 2>/dev/null | grep -E "$three"; }` Enter
Type `clear` Enter
Show

Type `for run in 1 2 3; do echo "run $run"; node; done; echo "$((1 + 2)) runs done"` Sleep 300ms Enter
# Each run takes a while: wait for the last one to finish.
Wait+Screen@10m /3 runs done/
Sleep 4s
