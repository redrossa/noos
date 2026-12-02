# A node in a container limited to 2 CPUs and 2 GB of memory shows those limits in
# `noos resources`, not the host's cores and memory: the steps of issue #38.
#
# Needs Docker, and a host with more than 2 CPUs and 2 GB of memory. Record from the repo
# root, after building the Linux release target, as the release does:
#   CC_x86_64_unknown_linux_musl=gcc mise x -- cargo build -p noos-cli --target x86_64-unknown-linux-musl
#   mise x -- vhs demos/resources-limits.tape

Output demos/resources-limits.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 560
Set TypingSpeed 35ms

# The musl build, which runs in Alpine, at the path the release archive unpacks it to.
Hide
Type `D="$(mktemp -d)" && mkdir "$D/noos-cli-x86_64-unknown-linux-musl" && cp target/x86_64-unknown-linux-musl/debug/noos "$D/noos-cli-x86_64-unknown-linux-musl/" && cd "$D"` Enter
Type `PS1='$ ' && clear` Enter
Show

Type `docker run -d --name limited --cpuset-cpus 0-1 --memory 2g -e NOOS_HOME=/data -v "$PWD/noos-cli-x86_64-unknown-linux-musl/noos:/usr/local/bin/noos:ro" alpine:3.22 noos start --foreground` Sleep 300ms Enter Sleep 3s
Type "docker exec limited noos resources" Sleep 300ms Enter Sleep 4s

Hide
Type `docker rm -f limited; cd - && rm -rf "$D"` Enter
Sleep 2s
