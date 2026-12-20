//! Peer-to-peer node for Noös.
//!
//! A **node** is the long-running program on each device (a daemon). Nodes talk
//! to each other directly with [iroh]: QUIC connections dialled by node ID, so
//! every hop is encrypted end to end and addressed by key, not by host.
//!
//! This crate is a library only. The `noos` binary (built by `noos-cli`) runs a node
//! in the foreground with `noos start --foreground` by calling [`Node::spawn`], and
//! starts the same command in the background for `noos start`, or when a command needs a
//! node that is not running.
//!
//! # Who talks to whom
//!
//! The CLI never talks to a remote node. It talks to *its* local node over a
//! local socket (a Unix domain socket, or a named pipe on Windows), and the local node
//! talks to the other nodes:
//!
//! ```text
//! node A                                                        node B
//!
//! noos ping B
//!   |  Client::ping (local socket)
//!   v
//! Node A  -------------------- iroh: ping --------------------> Node B
//! Node A  <-------------------- iroh: pong -------------------- Node B
//!   |  Pong { rtt, route, post_quantum }
//!   v
//! prints the round-trip time, the link it travelled on, and whether its keys are post-quantum
//! ```
//!
//! [`Client`] is the CLI half of that line, [`Node`] the daemon half.
//!
//! # One node per data directory
//!
//! Two commands started at the same moment would otherwise both decide no node is
//! running and start two daemons sharing one secret key and one socket. So a node
//! first takes an exclusive lock on `<data_dir>/node.lock`, and a second node in the
//! same directory fails with [`Error::AlreadyRunning`] instead.
//!
//! The lock is held by an open file, so a node that is killed leaves no lock behind.
//! A [`Config::socket_path`] that exists while the lock is free is therefore a
//! leftover file: the node that takes the lock deletes it and binds its own.
//!
//! [`Node::spawn`] binds the socket last, after the lock, the key and the endpoint,
//! so "the socket answers" is a reliable readiness signal for anything starting a
//! node in the background. [`Client::connect`] is how it asks.
//!
//! # Trust: one network, not a web of pairs
//!
//! A node is in **at most one network**, and trust belongs to that network rather
//! than to the pair of nodes that happened to meet. Everyone in it may reach
//! everyone else, and any member may invite a new one.
//!
//! Pairwise membership is what this design replaces. If A invites B and then C:
//!
//! ```text
//!   trust per pair              membership of the network
//!   A: {B, C}                   A: {B, C}
//!   B: {A}          ---->       B: {A, C}
//!   C: {A}                      C: {A, B}
//! ```
//!
//! With the left-hand lists, C pinging B fails because neither lists the other.
//! A **network** is a random [`NetworkId`] plus one member set that every member
//! holds a copy of, so the right-hand lists are what members actually store.
//!
//! A node in no network has [`Network::network`] == `None`. Inviting and being
//! accepted is what forms one.
//!
//! # Joining and inviting
//!
//! - `noos invite` on any member makes an [`Invite`]: the inviter's address plus a
//!   one-time secret. It deliberately carries no network ID, so a node that is in no
//!   network can be invited and start one.
//! - A node holds **one invite at a time**, in memory, for 10 minutes
//!   ([`Config::invite_ttl`]). Inviting again replaces it, so the code an earlier
//!   `noos invite` printed stops working at that moment; a code enrolls one node and is
//!   then gone; and past 10 minutes it is refused. A new invite, that timeout, or a node
//!   restart is all there is to retire a code, and a restart invalidates whatever the
//!   previous run issued because a code was never on disk.
//! - `noos join <invite>` dials the inviter and presents the secret, along with its own
//!   address. The inviter redeems the secret, records the joiner, saves its record, and
//!   answers with the network ID and every member of it except the joiner — itself
//!   included, since it is the one member this joiner can certainly dial. Presenting the
//!   secret correctly is what uses the invite up, even if the join then fails; a wrong
//!   secret does not. A node in no network makes one out of a join, and a node already in
//!   one refuses before dialling anyone.
//! - A join is announced *before* the joiner is answered: the inviter tells every member it
//!   has about the joiner, in parallel, and answers once each of them has acknowledged or
//!   run out of time. Each one is waited for [`Config::announce_timeout`], 5 seconds by
//!   default, and those waits overlap, so a network of unreachable members costs one
//!   timeout rather than one per member. A member named in the answer therefore already
//!   holds the joiner's address.
//! - A member that could not be reached is not a failed join, and is not dropped: it is
//!   still a member and the joiner is still told about it, because membership is stored
//!   rather than observed.
//! - A join is bounded by the node doing it: [`Config::join_limit`], 30 seconds by default,
//!   covers getting an address the inviter can dial, dialling the inviter, and waiting for
//!   its answer. That is what tells a person which thing failed — a node that never answered
//!   a dial is an unreachable node, an inviter that answered nothing is a timeout — rather
//!   than leaving `noos join` to give up first while its own node was still dialling. The
//!   client allows a join longer than the node does, [`JOIN_REQUEST_TIMEOUT`].
//! - A member accepts an announcement without seeing a secret of its own: iroh
//!   authenticates the sender by key, and what makes the announcement valid is that
//!   the sender is already a member.
//!
//! [`Client::invite`] returns the [`Invite`] to print, and the node keeps the code behind
//! it on its own: the command that printed it exits, and the invite stays valid until it
//! is replaced, used, or expired.
//!
//! # Keeping the member lists the same everywhere
//!
//! Two things keep a network's member lists in step:
//!
//! - A node that admits a join announces it to the members it has, which is how the members
//!   that were reachable at the time learn about the new one. The announcement carries the
//!   join's stamp, so a member that already holds a newer leave for that node keeps the
//!   leave. The joiner itself is handed the inviter's whole record, removal markers
//!   included, and merges it.
//! - Every new member connection starts with a hello and a sync: the two sides exchange
//!   their whole state for their shared network ID and merge it, before anything else
//!   travels on the connection. That is how a member that was *not* reachable catches up.
//!   A node dials every member as it starts, in the background, so a node that was offline
//!   catches up with no command; otherwise it happens on the first ping or announcement
//!   between the two. Lists for different network IDs are never merged, so a node can never
//!   be pulled into a stranger's network. A member that is not in the dialler's network any
//!   more says so, and the dialler records it as having left:
//!
//! ```text
//! A, B members          B offline while A invites C, and C joins
//!
//! A: {B, C}   B: {A}    <- B missed the announcement
//! B restarts, and dials A as it starts
//! they sync   ->  A: {B, C}   B: {A, C}
//! ```
//!
//! A member record holds more than an ID: it holds the addresses that member was
//! last reachable on, because two members must be able to dial each other without a
//! lookup service, which is exactly the situation in [`NetworkMode::LocalOnly`]. A node
//! holds no record of itself, so each side of a sync also sends the address it is on now,
//! stamped with its counter, and the newer address wins: a member that restarted on a new
//! port, or moved to a new IP, is reachable again after one sync.
//!
//! # Connections are dialled when needed, and held while they are useful
//!
//! Membership says who this node will talk to; it does not keep a connection open to all of them.
//! A join dials the inviter, an announcement dials each member the joiner was admitted by, a
//! ping dials the member it is asking, and a node that starts dials every member once, to sync. [`Network::members`] lists every member, and a [`Member`]
//! whose `connection` is `None` is one this node holds no connection to: nobody has dialled it
//! since this node started, or the connection that last reached it has ended.
//!
//! A `Some(route)` there is an observation, not a guess from the record: a node only learns whether
//! a member is reached directly or through a relay from a live connection to it. So the connection
//! a dial made is kept — reused by the next ping or announcement to that member, and hung up once
//! nobody has used it for [`Config::idle_limit`]. That is what lets `noos net` report the link a
//! `noos ping` just used, and what stops a node accumulating connections to members it has stopped
//! talking to. Both directions count: a node is as connected to a member that dialled it as to one
//! it dialled. None of it is in the network record, so a restart reports no links.
//!
//! A join is the one thing that does not leave a connection behind. The connection a joiner dialled
//! its inviter on carries an offer and an answer and then ends, so the members a join enrols are
//! members with no link until somebody dials them.
//!
//! # Asking whether a member is there
//!
//! [`Client::ping`] is the one request whose answer cannot be read out of this node's own state.
//! It dials a member on `noos/member/2`, sends a random nonce, and waits for a pong that carries
//! that nonce back: the nonce is what makes the answer an answer to *this* question, so a pong
//! for some other one is refused rather than counted as a live link.
//!
//! The node measures the round trip on that connection, from sending the ping to receiving the
//! answer, so what `noos ping` prints says nothing about the socket hop between the node and the
//! command. And the ping is dialled from the record, so a member this node was merely told about
//! is reachable on the address whoever told it had — the point of a member list carrying
//! addresses rather than names.
//!
//! A node refuses to ping a node ID it does not list before dialling anyone, because dialling it
//! would tell this node something about a stranger on the strength of nothing, and the answer it
//! wanted is already known: that is not my member. The other refusals say who said no: a member
//! that closed the connection because it does not list this node answers as rejected, a member
//! nothing connected to as unreachable, and a member that took the connection and said nothing on
//! it as a timeout after [`Config::ping_limit`]. As with a join, the client allows a ping longer
//! than the node allows itself ([`PING_REQUEST_TIMEOUT`]), so it is the node that gives up and
//! says which half of the exchange gave up on it.
//!
//! # Two protocols on the iroh side
//!
//! A node answers `noos/join/2` and `noos/member/2`, and the split is what keeps a
//! stranger from changing who is a member:
//!
//! - A joiner cannot be checked for membership, because it has none yet. So `noos/join/2`
//!   answers anyone, and everything it does depends on the one-time secret the joiner had
//!   to present. It does check one thing beyond the secret, because an offer names the
//!   address to record: that address has to belong to the node that is dialling, so holding
//!   a code does not let a node enroll some other node as a member.
//! - Everything else must come from a member. `noos/member/2` reads one message first, the
//!   hello naming the network the caller claims. For this node's network, it compares the
//!   caller's node ID — which iroh established during the handshake, from the certificate
//!   the dial was verified against — with the network record **before reading anything
//!   else**, and closes the connection with a reason when it is not a member. An "X joined"
//!   from a stranger would otherwise be how a stranger joins itself.
//!
//! An announcement is what a member sends on the member protocol: the announced node's ID
//! and the addresses it can be dialled on. The receiving node writes its record before it
//! answers, so an acknowledgement means the announcement is stored rather than merely sent.
//! Which members acknowledged one is not reported to anyone yet: a member that was told
//! nothing catches up at its next sync either way.
//!
//! # Leaving
//!
//! [`Client::leave`] stamps the leave with the next counter value, tells every member this
//! node can reach (in parallel, each within [`Config::announce_timeout`]), then forgets the
//! network ID and every entry, and retires the invite it held, so a code issued before the
//! leave cannot start a new network after it. It always succeeds: telling is best effort. The node keeps
//! its counter and its secret key, so its [`NodeId`] is unchanged and any member can invite
//! it again, with a join stamped above the leave.
//!
//! A member that missed the leave learns it from a member that heard it, when the two
//! sync, or from the node that left: that node answers every member dial with "not in your
//! network", and the dialler records the leave.
//!
//! A removal is recorded as a marker rather than deleted, otherwise an offline
//! member's older copy of the list would re-add the node at the next sync:
//!
//! ```text
//! A, B, C members       B offline while C leaves
//!
//! A: {B, C removed}     B: {A, C}      <- B's copy still holds C
//! B restarts and syncs with A
//! C stays removed on both
//! ```
//!
//! A later join must win over an older removal marker, so every join and leave carries a
//! stamp from a counter each node keeps, and for each node ID the change with the
//! highest stamp is the one that counts. A node moves its counter past every stamp it
//! hears about, so a change made after hearing of another is stamped above it.
//!
//! # Removing
//!
//! [`Client::remove`] removes another member for good: a lost or stolen device. The node
//! stops listing it, in its network and its resources, forgets the hardware it gave, hangs up
//! on it, and refuses it as it refuses a node that was never a member, a join included,
//! whatever code it holds. The removed node isn't told.
//!
//! A removal can't be a leave with a stamp, because a later join would beat it. So a node keeps
//! its removals as a set of node IDs beside its entries, which only grows, and a node in it is
//! not a member whatever its entry says. Members give each other their sets on an iroh protocol
//! of its own, `noos/removals/1`, and take one only from a member they haven't removed: as a node
//! starts, as a member joins, and straight after a set grows, so a removal reaches every member
//! that can be reached from one that knows of it. A node on noos 0.1.9 doesn't speak it, and
//! keeps the removed node as a member; its record, merged as before, can't bring that node back
//! to a node that knows of the removal.
//!
//! # Hardware
//!
//! A node reads the hardware of the machine it runs on once, as it starts: its system, CPU,
//! memory, disks and GPUs ([`Hardware`]). It gives that to every member on a third iroh
//! protocol, `noos/resources/1`, and keeps what each member gave it, so
//! [`Client::resources`] can report the whole network without dialling anyone.
//!
//! The reading starts with the node and runs beside it: [`Node::spawn`] waits a moment for
//! it, and a slow tool, such as a cold `system_profiler`, finishes in the background rather
//! than holding up the start. Until it does, [`Client::resources`] waits for it, within
//! [`RESOURCES_REQUEST_TIMEOUT`], and the node gives its members nothing.
//!
//! A member's hardware comes only from that member, and a node gives its own only to members
//! of its network. A node keeps trying each member it has not exchanged hardware with since
//! it started, or since that member last joined, so two members that can reach each other
//! see each other's current hardware within seconds. What a member gave is kept on disk, at
//! [`Config::resources_path`], so a member that is offline is still reported with it, and it
//! is forgotten when that member leaves, or when this node does. A node on noos 0.1.0 does
//! not speak the protocol, refuses the dial, and is reported with no hardware; nothing else
//! between the two changes.
//!
//! # Usage
//!
//! How much of its machine is in use, a node measures every 10 seconds, starting 10 seconds
//! after it starts: how busy its CPUs were since the last measurement, how much memory is free
//! for new work, and how much memory each `nvidia-smi` GPU has free ([`Usage`]). Until the
//! first measurement, none of it is known. Right after each one, the node gives it to every
//! member on a fourth iroh protocol, `noos/usage/1`, and [`Client::resources`] reports, beside
//! each member's hardware, the usage it gave in the last 30 seconds, or none.
//!
//! Like hardware, a member's usage comes only from that member, and a node gives its own only
//! to members of its network. It is kept in memory only. A node on noos 0.1.11 or earlier does
//! not speak the protocol, refuses the dial, and is reported with its usage unknown; nothing
//! else between the two changes.
//!
//! # Sockets
//!
//! A node can offer a Unix socket on its machine, such as an agent runtime's, or a TCP address,
//! such as a model server's, to the members of its network under a name ([`Client::expose`],
//! [`Client::expose_tcp`]), and a member can reach it as if it were local ([`Client::forward`]):
//! each connection a program makes on the member's machine is joined to a new connection the
//! exposing node makes to its socket, over a fifth iroh protocol, `noos/forward/1`, which carries
//! only the name, so either end may be a Unix socket or a TCP address. Windows has no Unix
//! sockets, so a node there offers TCP addresses only. The node connects only to the paths and
//! addresses it was given, as the user it runs as,
//! only for members of its network, and never into its own data folder, whose socket controls
//! it. The names are kept in [`Config::exposed_path`], whatever the node's network does. A node on
//! noos 0.1.12 or earlier doesn't speak the protocol and is reported as exposing nothing. The
//! `forward` and `sockets` modules say how.
//!
//! # Services
//!
//! A node gives the names it exposes, never the paths or addresses behind them, to every member
//! on a sixth iroh protocol, `noos/services/1`, at once when they change and as it starts, and
//! keeps the names each member gave it in [`Config::services_path`], so [`Client::services`] can
//! list every name in the network, and the nodes that expose it, without dialling anyone. That is
//! what lets `noos forward` go to whichever node exposes a name. As with hardware, a member's
//! names come only from that member, and a node gives its own only to members of its network. A
//! node on noos 0.1.15 or earlier doesn't speak the protocol and gives no names. The `services`
//! module says how.
//! # Running commands
//!
//! A member can run a command on another node, such as `nvidia-smi` on the device with the GPU
//! ([`Client::run`]): the node it asks dials the member on a seventh iroh protocol, `noos/run/1`,
//! and the member starts the command, with no shell, as the user its node runs as, in that user's
//! home directory, with its node's environment. Its stdin, stdout, stderr and exit code travel
//! over that connection, and a connection that closes before the command ends stops it, so a
//! `noos run` stopped with Ctrl+C stops its command too.
//!
//! A node runs commands only for members of its network that its owner allowed, by node ID
//! ([`Client::accept_runs_add`]), and for none until then. The list is kept in
//! [`Config::accept_runs_path`], and a member is dropped from it as soon as it stops being a
//! member. Every run a node refuses, starts or sees end is a line in [`Config::runs_log_path`],
//! which only the node's user can read. A node on noos 0.1.15 or earlier doesn't speak the
//! protocol, and is reported as not accepting runs. The `run`, `accept_runs` and `runs_log`
//! modules say how.
//!
//! A command can also run in a copy of a folder on the machine that asked for it
//! ([`Client::run_here`]), such as a project to build where the GPU is. The folder travels on the
//! same connection before the command starts, and is kept on the member in a folder only its
//! node's user can read, in [`Config::runs_path`]. Once the command ends, or is stopped, the
//! changes it made there travel back, and are written into the folder, except where the folder
//! changed too while it ran; then the version there is kept, and the run's goes beside it. The
//! copy is deleted once the run is over. The `folder` module says how.
//!
//! # Names
//!
//! A node has a short name, such as `forge`, which `noos net` shows and every command that takes a
//! node ID also takes ([`NodeName`]). Until its owner sets or clears one, it is the node's hostname
//! as it starts, made into a name. A node gives its name to every member, and keeps each member's,
//! so [`Client::names`] answers without dialling anyone. A node on noos 0.1.33 or earlier has none.
//! The `node_name` module says what a name is.
//!
//! # The network's name
//!
//! A network has a short name too, such as `reno`, which every member shares and `noos net` shows
//! ([`NetworkName`]). It has none until a member sets one, and any member may set or clear it.
//! Every member passes on the name it has to the members it reaches, and of changes made apart,
//! every member ends with the one made last. A node on noos 0.1.40 or earlier neither learns it
//! nor passes it on. The `network_name` module says how.
//!
//! # The network as files
//!
//! A node on Linux or macOS also serves its network as a tree of files, over 9P2000.L on
//! [`Config::tree_path`], `noos.9p` in its data folder, so a program or an agent reads what
//! `noos net`, `noos resources`, `noos ping` and `noos exposed` print with plain file reads, and
//! runs commands with plain file writes, for instance through Linux's
//! `mount -t 9p -o trans=unix,version=9p2000.L`:
//!
//! ```text
//! version                  noos-9p-v0
//! self                     this node's ID
//! network                  the network's ID, or nothing in no network
//! resources                what `noos resources` prints
//! run/                     runs on the node noos chooses, as `noos run` without a node ID
//!   new                    a JSON line written here starts a run, then reads its number
//!   <N>/                   node, stdin, stdout, stderr and status of run N
//! nodes/<NODE_ID>/         one per node `noos resources` lists
//!   resources              its block in `noos resources`, after its first line, unindented
//!   ping                   a member's: reading it pings the member
//!   exposed                this node's: what `noos exposed` prints
//!   run/                   a member's: runs on that member, as `noos run <NODE_ID>`
//! ```
//!
//! What a file reads is computed when it is opened, but for a run's files, which follow its
//! command; nothing but a `run/new` and a run's `stdin` can be written. A run's directory stays
//! until its command has ended and none of its files has been open for [`Config::run_keep`], 60
//! seconds. The socket is there from just before the node's own socket answers until the node
//! stops, and only the user the node runs as can connect to it. Windows has no `noos.9p`.
//!
//! With [`Config::tree_address`], from `NOOS_9P_ADDRESS`, a node on any platform also serves the
//! same tree on that loopback TCP address, for clients that can't use a Unix socket, such as every
//! client on Windows. Any program on the machine can connect to a TCP address, so an attach there
//! must name a token as its attach name (`aname`): 32 lowercase hex characters, new each time the
//! node starts, in [`Config::tree_token_path`], `9p-token` in the data folder, which only the
//! user the node runs as can read. Any other attach fails with `EACCES`. A node that can't listen
//! on the address doesn't start. The `tree`, `tree_runs` and `ninep` modules say how.
//!
//! # State
//!
//! A node keeps its state in [`Config::data_dir`], which [`Node::spawn`] creates with
//! mode `0700`: its ed25519 secret key at [`Config::secret_key_path`] (mode `0600`, so
//! only its owner can read it), the lock that says which node owns the directory, and
//! [`Config::log_path`], where a node started in the background writes its output. The
//! secret key is never printed or logged; [`iroh::SecretKey`]'s `Debug` is already
//! redacted.
//!
//! Windows has no modes, so there the directory and every file a node creates in it get an
//! access list of their own instead, which lets in the user the node runs as and nobody
//! else, set in the call that creates them. A file takes its folder's list otherwise, and a
//! `NOOS_HOME` may be a folder other users can read. The named pipe is created the same
//! way, owned by that user, and a command checks the owner before it sends anything.
//!
//! A node writes [`Config::network_path`] only once it has a network, so the file's
//! absence means the node has never been in one. That record is the node's counter, the
//! same network ID every member holds, and one entry per other node the network has
//! had: its node ID, the addresses it was last reachable on (which is what makes a member
//! dialable again after a restart with no lookup service to ask), and its latest join or
//! leave with its stamp. A node that left stays there as a removal marker and is never
//! reported as a member. Beside the entries are the nodes removed from the network. The
//! counter is kept even with no network, so a node that left and is invited again stamps
//! above its own leave. JSON with a `version` (2), mode `0600`.
//!
//! [`Node::spawn`] reads it once and the node keeps the record in memory behind a lock,
//! so a request never opens the file; every change is written back by syncing a temp file
//! and renaming it over the record, so a reader sees either the whole old record or the
//! whole new one, never half of either. A record whose `version` this build does not
//! understand stops the node from starting, because starting over would quietly mean
//! trusting none of the members it had.
//!
//! The one invite a node may still accept is the other thing it keeps nowhere on disk: it
//! lives in memory until it is replaced, used, or past [`Config::invite_ttl`], so a
//! restarted node accepts none of the codes its predecessor issued.
//!
//! [iroh]: https://docs.rs/iroh

mod accept_runs;
mod client;
mod config;
mod connections;
mod dns;
mod dnsd;
mod error;
mod folder;
mod forward;
mod frame;
mod fs;
mod hardware;
mod invite;
mod key_exchange;
mod local;
mod lock;
mod membership;
mod names;
mod network;
mod network_id;
mod network_name;
mod network_store;
mod ninep;
mod node;
mod node_id;
mod node_name;
mod placement;
mod probe;
mod protocol;
mod remote;
mod removals;
mod resources;
mod run;
mod runs_log;
mod services;
mod sockets;
mod text;
mod tree;
mod tree_runs;
mod usage;

pub use client::{
    Client, ConnectEvent, ConnectInput, ConnectOutput, JOIN_REQUEST_TIMEOUT, LEAVE_REQUEST_TIMEOUT,
    LOCAL_REQUEST_TIMEOUT, PING_REQUEST_TIMEOUT, RESOURCES_REQUEST_TIMEOUT,
};
pub use config::{
    Config, DEFAULT_ANNOUNCE_TIMEOUT, DEFAULT_DNS_ADDRESSES, DEFAULT_IDLE_LIMIT,
    DEFAULT_INVITE_TTL, DEFAULT_JOIN_LIMIT, DEFAULT_PING_LIMIT, DEFAULT_RUN_KEEP, DnsAddress,
    ENV_9P_ADDRESS, ENV_DNS_ADDRESS, ENV_HOME, ENV_NETWORK, ENV_TEST_DNS_ADDRESSES,
    ENV_TEST_HOSTNAME, ENV_TEST_KEY_EXCHANGES, ENV_TEST_ROOT, ENV_TEST_RUN_KEEP, NETWORK_LOCAL,
    NetworkMode, Platform, Shared, TreeAddress,
};
pub use dns::{
    DNS_SETUP_FIRST_ADDRESS, DNS_SETUP_FIRST_PORT, DNS_SETUP_JOB, DNS_SETUP_LAST_ADDRESS,
    DNS_SETUP_LAST_PORT, DNS_SETUP_LINUX_PORT_FILE, DNS_SETUP_PLIST, DNS_SETUP_PORT_FILE,
    DNS_SETUP_UNIT, DNS_SETUP_UNIT_FILE, Dns, DnsService,
};
pub use error::{Error, Result};
pub use forward::join_streams;
pub use hardware::{Cpu, Disk, Gpu, GpuMemory, Hardware, MemberHardware, Resources, Usage};
pub use invite::Invite;
pub use network::{Member, Network, Pong, Route};
pub use network_id::NetworkId;
pub use network_name::NetworkName;
pub use node::Node;
pub use node_id::NodeId;
pub use node_name::{NamedNode, NodeName};
pub use placement::{Needs, Place, fits, free_threads, parse_cpus, parse_size, places, tries_next};
pub use run::{RunEvent, RunInput, RunOutput, RunStop};
pub use services::Service;
pub use sockets::{Address, Exposed, SocketName, TcpAddress, absolute_path};
pub use text::{
    exposed_text, format_rtt, format_size, hardware_lines, ping_line, resources_text, route_word,
};
