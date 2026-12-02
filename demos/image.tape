# Two nodes in containers of the noos image form a network, list it, ping each other, and stop.
#
# Record from the repo root, after building this commit's image for this machine as noos:demo.
# On linux/amd64:
#   cargo build --profile dist --locked -p noos-cli --target x86_64-unknown-linux-musl
#   mkdir -p target/image/amd64 && cp target/x86_64-unknown-linux-musl/dist/noos target/image/amd64/
#   docker build -f docker/noos.Dockerfile --build-arg VERSION=<X.Y.Z> -t noos:demo target/image
#   mise x -- vhs demos/image.tape

Output demos/image.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 600
Set TypingSpeed 35ms

# Two containers, "desktop" and "laptop", on a Docker network of their own, local-only.
Hide
Type `docker network create noos-demo >/dev/null` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "docker run --rm noos:demo noos --version" Sleep 300ms Enter Sleep 2s
Type "docker run -d --name desktop --network noos-demo -e NOOS_NETWORK=local noos:demo" Sleep 300ms Enter Sleep 1s
Type "docker run -d --name laptop --network noos-demo -e NOOS_NETWORK=local noos:demo" Sleep 300ms Enter Sleep 1s
Type `docker exec laptop noos join "$(docker exec desktop noos invite)"` Sleep 300ms Enter Sleep 2s
Type "docker exec laptop noos net" Sleep 300ms Enter Sleep 2s
Type `docker exec laptop noos ping "$(docker exec desktop noos net | awk '/^self/ { print $2 }')"` Sleep 300ms Enter Sleep 2s
Type "docker stop laptop desktop && docker ps -a --filter network=noos-demo --format '{{.Names}}: {{.Status}}'" Sleep 300ms Enter Sleep 4s

Hide
Type `docker rm -f laptop desktop >/dev/null; docker network rm noos-demo >/dev/null` Enter
Sleep 2s
