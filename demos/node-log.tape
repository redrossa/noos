# A test whose node fails to start shows that node's log in its failure.
#
# The cli tests' `node_log::fixture` runs `noos invite` with a broken network record when
# NODE_LOG_FIXTURE names how, and fails on purpose. Its failure shows the node's log, read
# before the test's temporary folder went away.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/node-log.tape

Output demos/node-log.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 640
Set TypingSpeed 35ms

# Build the tests off camera, so the recording shows the run alone.
Hide
Type `cargo test -p noos-cli --test cli --no-run 2>/dev/null; PS1='$ ' && clear` Enter
Wait+Line@10m /^\$ ?$/
Show

Type `NODE_LOG_FIXTURE=assert cargo test -q -p noos-cli --test cli node_log::fixture -- --exact 2>/dev/null | sed -n '/^---- /,/^note:/p'` Sleep 300ms Enter
Wait+Screen@1m /RUST_BACKTRACE/
Sleep 4s
