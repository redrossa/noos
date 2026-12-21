# The four tests of the Linux global DNS setup's drop-in ordering and diagnostics, run three
# times over in this worktree's gate container. The device-changing integration tests need
# passwordless sudo and systemd-resolved, so they run on CI rather than in this container.
#
# Record from the repo root, after building noos into target/debug:
#   docker run --rm -u "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD:/vhs" -w /vhs \
#     ghcr.io/charmbracelet/vhs:v0.12.1 demos/linux-dns-test-setup.tape

Output demos/linux-dns-test-setup.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 760
Set TypingSpeed 20ms

# Build the tests once off camera, so the recording shows the runs.
Hide
Type `T='the_global_drop_in_is_named_99_when_that_sorts_after_every_other the_global_drop_in_is_named_after_the_last_drop_in_by_bytes a_global_dns_server_that_resolvectl_lists_is_not_missing a_global_dns_server_that_resolvectl_does_not_list_is_missing'` Enter
Type `gate() { docker compose -p impl-243 run --rm gate "$@"; }` Enter
Type `gate cargo test -p noos-cli --test dns_setup_linux --no-run >/dev/null 2>&1; PS1='$ ' && clear` Enter
Wait+Line@30m /^\$ ?$/
Show

Type `echo $T | tr ' ' '\n'` Sleep 300ms Enter Sleep 2s
Type `for i in $(seq 1 3); do echo "run $i: $(gate cargo test -p noos-cli --test dns_setup_linux --locked -- --exact $T 2>&1 | grep -c ' \.\.\. ok$') of 4 passed"; done` Sleep 300ms Enter
Wait+Screen@10m /run 3: \d of 4 passed/
Sleep 3s
