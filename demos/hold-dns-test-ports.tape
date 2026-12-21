# The three DNS tests that held a port dns_port found, run ten times by exact name with the
# other DNS tests beside them: every run shows all three ok. Recorded on macOS, where they failed.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/hold-dns-test-ports.tape

Output demos/hold-dns-test-ports.gif

Set Shell "bash"
Set FontSize 14
Set Width 1400
Set Height 820
Set TypingSpeed 20ms

# Build the tests off camera, so the recording shows the runs alone.
Hide
Type `cargo test -p noos-cli --test cli --no-run 2>/dev/null; PS1='$ ' && clear` Enter
Wait+Line@20m /^\$ ?$/
Type `three='^test (dns_lookups::a_port_in_use_is_not_answering_until_it_is_free|dns_lookups::one_transport_in_use_still_answers_on_the_other|common::a_freed_port_is_answered_on_without_a_status_command) '` Enter
Type `dns() { cargo test -p noos-cli --test cli -- dns_lookups:: common::a_freed_port_is_answered_on_without_a_status_command 2>/dev/null | grep -E "$three" | sort; }` Enter
Type `clear` Enter
Show

Type `for run in $(seq 10); do echo "run $run"; dns; done; echo "$((5 + 5)) runs done"` Sleep 300ms Enter
# Each run takes a few seconds: wait for the last one to finish.
Wait+Screen@10m /10 runs done/
Sleep 4s
