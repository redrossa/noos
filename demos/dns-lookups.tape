# Two nodes on this machine form a network. "forge" exposes a model server, and "laptop" names the
# network and turns `dns` on, so laptop answers DNS lookups of the network's services by name: a
# program on laptop reaches the model server at model.<NETWORK>.noos, the address `noos dns` shows
# for it. A lookup of a name under another network's name is NXDOMAIN, and one that doesn't end in
# .noos is REFUSED.
#
# Record from the repo root, after `cargo build -p noos-cli`:
#   mise x -- vhs demos/dns-lookups.tape

Output demos/dns-lookups.gif

Set Shell "bash"
Set FontSize 18
Set Width 1400
Set Height 600
Set TypingSpeed 35ms

# Two nodes, "forge" and "laptop", each with its own data folder, on a local-only network, and a
# model server on forge that answers on 127.0.0.1:18080.
Hide
Type `export PATH="$PWD/target/debug:$PATH" NOOS_NETWORK=local D="$(mktemp -d)" && cd "$D"` Enter
Type `forge() { NOOS_HOME="$D/forge" noos "$@"; }; laptop() { NOOS_HOME="$D/laptop" noos "$@"; }` Enter
Type `mkdir api && echo '{"models":["forge-llm"]}' > api/tags` Enter
Type `python3 -m http.server 18080 --bind 127.0.0.1 >/dev/null 2>&1 &` Enter
Type `laptop join "$(forge invite)"` Enter
Sleep 2s
# `lookup NAME` asks the node on 127.0.0.1:5380 for NAME's A record and prints what comes back.
Type `printf '%s\n' 'import socket, struct, sys' 'name = sys.argv[1]' 'query = struct.pack(">HHHHHH", 4660, 256, 1, 0, 0, 0)' 'for label in name.rstrip(".").split("."): ' '    query += bytes([len(label)]) + label.encode()' 'query += b"\x00" + struct.pack(">HH", 1, 1)' 'sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)' 'sock.settimeout(5)' 'sock.sendto(query, ("127.0.0.1", 5380))' 'answer, _ = sock.recvfrom(512)' 'rcode = struct.unpack(">H", answer[2:4])[0] & 15' 'records = struct.unpack(">H", answer[6:8])[0]' 'at = 12' 'while answer[at]: at += answer[at] + 1' 'at += 5' 'words = {0: "no error", 3: "NXDOMAIN", 5: "REFUSED"}' 'line = words.get(rcode, "rcode " + str(rcode))' 'if records:' '    while answer[at]: at += answer[at] + 1' '    at += 1 + 4' '    ttl = struct.unpack(">I", answer[at:at + 4])[0]' '    address = socket.inet_ntoa(answer[at + 6:at + 10])' '    line += ", 1 A record: " + address + " (TTL " + str(ttl) + "s)"' 'print(name + ": " + line)' > lookup.py` Enter
Type `lookup() { python3 lookup.py "$1"; }` Enter
Type `PS1='$ ' && clear` Enter
Show

Type "forge expose model tcp:127.0.0.1:18080" Sleep 300ms Enter Sleep 2s
Type "laptop net name reno" Sleep 300ms Enter Sleep 3s
Type "laptop dns" Sleep 300ms Enter Sleep 1s
Type "laptop dns on" Sleep 300ms Enter Sleep 2s
Type "laptop dns" Sleep 300ms Enter Sleep 2s
Type "lookup model.reno.noos" Sleep 300ms Enter Sleep 2s
Type "lookup MODEL.RENO.NOOS." Sleep 300ms Enter Sleep 2s
Type "lookup model.granite.noos" Sleep 300ms Enter Sleep 2s
Type "lookup example.com" Sleep 300ms Enter Sleep 2s

Hide
Type `kill %1; laptop stop; forge stop; cd / && rm -rf "$D"` Enter
Sleep 2s