# The four tests of the Linux global DNS setup's drop-in ordering and diagnostics, run three
# times over with the test executable built in the gate container and copied to target/debug.
# The VHS image has no Docker CLI, so the tape runs that executable directly. The
# device-changing integration tests need passwordless sudo and systemd-resolved, so they run
# on CI rather than in this container.
#
# Record from the repo root, after building noos and copying the test executable into
# target/debug:
#   docker run --rm -u "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD:/vhs" -w /vhs \
#     ghcr.io/charmbracelet/vhs:v0.12.1 demos/linux-dns-test-setup.tape

Output demos/linux-dns-test-setup.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 760
Set TypingSpeed 20ms

Hide
Type `T='the_global_drop_in_is_named_99_when_that_sorts_after_every_other the_global_drop_in_is_named_after_the_last_drop_in_by_bytes a_global_dns_server_that_resolvectl_lists_is_not_missing a_global_dns_server_that_resolvectl_does_not_list_is_missing'` Enter
Type `dns() { target/debug/dns_setup_linux "$@"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

Type `echo $T | tr ' ' '\n'` Sleep 300ms Enter Sleep 2s
Type `for i in $(seq 1 3); do echo "run $i: $(dns --exact $T 2>&1 | grep -c ' \.\.\. ok$') of 4 passed"; done` Sleep 300ms Enter
Wait+Screen@10m /run 3: \d of 4 passed/
Sleep 3s
