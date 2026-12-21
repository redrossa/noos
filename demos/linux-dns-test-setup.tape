# The issue's global DNS test, and the test of its setup past a 90- drop-in that empties DNS=,
# on a Linux device with systemd-resolved, passwordless sudo and nftables, whose
# /etc/systemd/resolved.conf.d holds a copy of GitHub's 90-egress-proxy.conf. Each run sets
# CI=true, under which a test without those fails instead of skipping.
#
# Record it as a user with passwordless sudo, from the repo root, on such a device, after
# building noos and the test executable and copying that to target/debug/dns_setup_linux:
#   cargo build -p noos-cli
#   cp "$(cargo test -p noos-cli --test dns_setup_linux --no-run --message-format=json |
#     jq -r 'select(.target.name == "dns_setup_linux") | .executable // empty')" target/debug/dns_setup_linux
#   mise x -- vhs demos/linux-dns-test-setup.tape

Output demos/linux-dns-test-setup.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 900
Set TypingSpeed 20ms

Hide
Type `T='setup_sends_noos_names_to_the_node_past_a_global_dns_server setup_sends_noos_names_past_a_global_dns_server_and_a_90_drop_in_that_empties_dns'` Enter
Type `dns() { CI=true target/debug/dns_setup_linux --exact $T 2>&1 | grep -E '^test |^test result|skipped'; }` Enter
Type `D=/etc/systemd/resolved.conf.d && M=$([ -d $D ] || echo y) && sudo mkdir -p $D` Enter
Type `PS1='$ ' && clear` Enter
Show

Type `printf '[Resolve]\nDNS=\n' | sudo tee $D/90-egress-proxy.conf && sudo systemctl restart systemd-resolved` Sleep 300ms Enter Sleep 2s
Type `ls $D && resolvectl dns` Sleep 300ms Enter Sleep 2s
Type `for i in 1 2 3; do echo "run $i:"; dns; done; echo "ran $i times"` Sleep 300ms Enter
Wait+Screen@10m /ran 3 times/
Sleep 1s
Type `ls $D && resolvectl dns` Sleep 300ms Enter
Sleep 4s

Hide
Type `sudo rm $D/90-egress-proxy.conf && { [ -z "$M" ] || sudo rmdir $D; } && sudo systemctl restart systemd-resolved` Enter
Sleep 2s
