# A Windows node and a Linux node form a network, list it, and ping each other.
#
# The Windows node is the Windows build of noos, run with Wine in the `windows` container,
# which shares this machine's network. Record from the repo root, after
# `cargo build -p noos-cli` and `docker compose build windows`:
#   mise x -- vhs demos/windows.tape

Output demos/windows.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 640
Set TypingSpeed 35ms

# "linux" runs here with its own data folder; "windows" runs in the container, in its
# default data folder, %LOCALAPPDATA%\noos. Both on a local-only network.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)"` Enter
Type `docker compose run -d --name noos-windows-demo windows >/dev/null 2>&1` Enter
Type `docker exec noos-windows-demo noos-build && echo "build""ready"` Enter
Wait+Screen@10m /buildready/
Type `linux() { NOOS_HOME="$D/linux" noos "$@"; }` Enter
Type `windows() { docker exec -e NOOS_NETWORK=local noos-windows-demo noos "$@"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "windows start && windows status" Sleep 300ms Enter Sleep 4s
Type "windows start --foreground; echo exit $?" Sleep 300ms Enter Sleep 3s
Type `linux join "$(windows invite)"` Sleep 300ms Enter Sleep 4s
Type "windows net" Sleep 300ms Enter Sleep 3s
Type `windows ping "$(linux net | awk '/^self/ { print $2 }')"` Sleep 300ms Enter Sleep 4s
Type `linux ping "$(windows net | awk '/^self/ { print $2 }')"` Sleep 300ms Enter Sleep 3s

Hide
Type `linux stop; docker rm -f noos-windows-demo >/dev/null; rm -rf "$D"` Enter
Sleep 3s
