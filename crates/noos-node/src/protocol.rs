//! The local socket protocol: the frames a [`Client`](crate::Client) and a
//! [`Node`](crate::Node) exchange.
//!
//! The frames themselves are [`frame`]'s: a 4-byte big-endian length, then that many
//! bytes of [`postcard`]. What this module adds is the two message types for the socket
//! between a node and the `noos` commands on its own machine, where whoever connects is
//! the node's own user. The [iroh protocols](crate::remote) frame messages the same way
//! and share nothing else with these.
//!
//! A connection is asked for one message and answered, and stays open for the next one,
//! so a command needs one connection rather than a handshake per request. A request that
//! cannot be answered is answered with [`Reply::Failed`], because the socket has no other
//! way to say which thing went wrong.
//!
//! [`Request::Hello`], [`Request::Shutdown`], [`Request::Invite`],
//! [`Request::Network`], [`Request::Join`], [`Request::Ping`], [`Request::Leave`],
//! [`Request::Resources`], [`Request::Remove`], [`Request::Usage`], [`Request::Expose`],
//! [`Request::Unexpose`], [`Request::Exposed`], [`Request::Forward`], [`Request::ExposeTcp`],
//! [`Request::PingWithKeyExchange`], [`Request::Services`], [`Request::AcceptRuns`],
//! [`Request::AcceptRunsAdd`], [`Request::AcceptRunsRemove`], [`Request::Run`],
//! [`Request::RunHere`], [`Request::Connect`], [`Request::Names`], [`Request::SetName`],
//! [`Request::Dns`], [`Request::SetDns`], [`Request::NetworkName`] and
//! [`Request::SetNetworkName`] exist today.
//!
//! [`Request::Forward`] is the one request after which a connection stops carrying frames: once
//! the node answers [`Reply::Forwarding`], the connection carries the bytes of the socket it was
//! joined to, both ways, until either end closes.
//!
//! [`Request::Connect`] is answered [`Reply::Forwarding`] too, and after it the connection
//! carries [`ConnectInput`] and [`ConnectOutput`] frames: a command's standard input and output
//! joined to a socket, with the command's end of standard input ending only what it sends, while
//! the socket still sends what it has.
//!
//! [`Request::Run`] is the one after which a connection carries other frames: once the node
//! answers [`Reply::Running`], the command sends [`RunInput`] frames and the node [`RunOutput`]
//! ones, until the run ends or either end closes. A command that closes the connection is one
//! that stops the run.
//!
//! [`Request::RunHere`] is answered [`Reply::SendCopy`], after which the command sends the folder
//! as [`RunInput::Item`] frames, and then [`Reply::RunningHere`], after which the connection
//! carries the run as it does for [`Request::Run`], with the changes the run made as
//! [`RunOutput::Item`] frames before [`RunOutput::Exited`].
//!
//! [`frame`]: crate::frame

use std::time::Duration;

use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};

use crate::{Hardware, Invite, NetworkId, Route, Usage};

/// The protocol version a node reports in its [`Reply::Hello`].
///
/// Nothing acts on a mismatch yet; it travels with the reply so that a newer client can
/// report "this node speaks an older protocol" instead of failing on a frame it cannot
/// parse. Which is what a version is for: a node that has never heard of
/// [`Request::Join`] answers it with nothing at all, and "no node is running" is the wrong
/// thing to say about a node that is running and merely older.
///
/// # Versions
///
/// - **19**, today: [`Reply::Dns`] gained the address and port the node answers DNS queries on
///   and whether it answers there now, so it changed shape: a command on protocol 18 or below
///   cannot read it, which is why [`Client::dns`](crate::Client::dns) says the node is outdated
///   rather than failing on the frame. Nothing older moved.
/// - **18**: [`Request::NetworkName`], [`Request::SetNetworkName`],
///   [`Reply::NetworkName`] and [`Reply::NetworkNameSet`] were added, each after the last
///   variant, so nothing older moved.
/// - **17**: [`Request::Dns`], [`Request::SetDns`], [`Reply::Dns`] and
///   [`Reply::DnsSet`] were added, each after the last variant, so nothing older moved.
/// - **16**: [`Request::Names`], [`Request::SetName`], [`Reply::Names`] and
///   [`Reply::NameSet`] were added, each after the last variant, so nothing older moved.
/// - **15**: [`Request::Connect`] was added, after the last variant, answered with the
///   existing [`Reply::Forwarding`], after which the connection carries [`ConnectInput`] and
///   [`ConnectOutput`] frames. [`Request::Forward`] keeps its own continuation.
/// - **14**: [`Request::RunHere`], [`Reply::SendCopy`], [`Reply::RunningHere`],
///   [`RunInput::Item`], [`RunInput::Stop`] and [`RunOutput::Item`] were added, each after the last
///   variant, so nothing older moved.
/// - **13**: [`Request::AcceptRuns`], [`Request::AcceptRunsAdd`],
///   [`Request::AcceptRunsRemove`] and [`Request::Run`], their replies, and the failures
///   [`Failure::DoesNotAcceptRuns`], [`Failure::CouldNotStart`] and [`Failure::NotAllowedToRun`]
///   were added, each after the last variant, so nothing older moved.
/// - **12**: [`Request::Services`] and [`Reply::Services`] were added, each after the last
///   variant, so nothing older moved.
/// - **11**: [`Request::PingWithKeyExchange`] and [`Reply::PongWithKeyExchange`] were
///   added, each after the last variant, so nothing older moved. A command on protocol 10 still
///   asks with [`Request::Ping`] and is answered [`Reply::Pong`], which keeps its shape.
/// - **10**: [`Request::ExposeTcp`] was added, after the last variant, so nothing older
///   moved. A [`ReportedSocket`]'s path may now be a TCP address, `tcp:<HOST>:<PORT>`, which a
///   command on protocol 9 shows as it would a path.
/// - **9**: [`Request::Expose`], [`Request::Unexpose`], [`Request::Exposed`] and
///   [`Request::Forward`], their replies, and the failures [`Failure::InsideDataDir`],
///   [`Failure::NotExposed`], [`Failure::DoesNotExpose`] and [`Failure::CouldNotConnect`] were
///   added, each after the last variant, so nothing older moved.
/// - **8**: [`Request::Usage`] and [`Reply::Usage`] were added, each as the last
///   variant, so nothing older moved. [`Reply::Resources`] keeps its shape, so a command on an
///   older noos still reads it.
/// - **7**: [`Request::Remove`], [`Reply::Removed`], [`Failure::RemoveSelf`] and
///   [`Failure::Removed`] were added, each as the last variant, so nothing older moved.
/// - **6**: [`Request::Resources`] and [`Reply::Resources`] were added, each as the
///   last variant, so nothing older moved.
/// - **5**: [`Request::Leave`], [`Reply::Left`] and [`Failure::NotInNetwork`] were
///   added, each as the last variant, so nothing older moved.
/// - **4**: [`Request::Ping`] and [`Reply::Pong`] were added, [`Failure::NotMember`]
///   was added as the last failure variant, and a member in [`Reply::Network`] now carries the
///   link a dial of it last saw. Nothing older moved, and only [`Reply::Network`] changed
///   shape — which is the frame a client that knows only version 3 cannot read, and therefore
///   the reason the version moved rather than a number that changed for neatness.
/// - **3**: [`Failure::Timeout`] was added, as the last variant, so every older
///   failure keeps the number it had. A node that has never heard of it cannot read that
///   reply, which is the difference a version is for.
/// - **2**: [`Request::Join`], [`Reply::Joined`] and [`Reply::Failed`] were added. Nothing
///   before them moved, so a client that only asks the older requests still gets the same
///   answers from this node.
/// - **1**: [`Request::Hello`], [`Request::Shutdown`], [`Request::Invite`] and
///   [`Request::Network`].
pub(crate) const PROTOCOL_VERSION: u32 = 19;

/// A request from [`Client`](crate::Client) to [`Node`](crate::Node).
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Request {
    /// Who is on this socket? Answer with the node ID and the protocol version.
    ///
    /// [`Client::connect`](crate::Client::connect) sends this as its first act, which
    /// is what turns "something answered" into "a node answered".
    Hello,
    /// Stop this node.
    Shutdown,
    /// Issue a one-time invite to this node's network.
    ///
    /// The reply carries the ticket. The node holds the code behind it for a while on its
    /// own, so this connection is not what keeps the invite alive: see [`Reply::Invite`].
    Invite,
    /// Which network is this node in, and who is in it with it?
    ///
    /// Read-only: it reports what the node has stored, and asks no one else.
    Network,
    /// Join the network an invite offered, answering for the node this socket belongs to.
    ///
    /// The ticket is not what travels: the CLI has already read it, and the node needs
    /// exactly two things from it — the secret to present, and the address to dial. The
    /// ticket's own encoding is the CLI's business, and a node re-reading one would only
    /// be able to report a failure to read it in words of its own.
    Join {
        /// The secret the invite carried, presented to the node it was issued by.
        secret: [u8; Invite::SECRET_LEN],
        /// The inviter, as the invite knows it: its node ID and the addresses to dial it
        /// on.
        inviter: EndpointAddr,
    },
    /// Ask this node to ping another node.
    ///
    /// The node dials that member on the member protocol, so the answer is something this
    /// node's own state could not say: whether that member is there, whether it answers, and
    /// how the answer travelled. This node refuses a node it does not list before dialling
    /// anyone.
    Ping {
        /// The node to ping, as the 32 bytes of its node ID.
        node: [u8; 32],
    },
    /// Leave this node's network: tell the members it can reach, then forget the network.
    ///
    /// Refused with [`Failure::NotInNetwork`] when this node is in no network.
    Leave,
    /// What hardware does this node have, and what did each member give it?
    ///
    /// Read-only, like [`Request::Network`]: nothing is dialled to answer it.
    Resources,
    /// Remove a member from this node's network, for good.
    ///
    /// Refused with [`Failure::NotInNetwork`] in no network, [`Failure::RemoveSelf`] for this
    /// node itself, and [`Failure::NotMember`] for a node this node doesn't list, in that order.
    /// Answered once this node has stopped taking that member: the other members learn of it
    /// afterwards, from this node or from any member that knows of it.
    Remove {
        /// The member to remove, as the 32 bytes of its node ID.
        node: [u8; 32],
    },
    /// How busy is this node, and how busy did each member last say it was?
    ///
    /// Read-only, like [`Request::Resources`]: nothing is dialled to answer it.
    Usage,
    /// Offer the Unix socket at `path` to the members of this node's network as `name`,
    /// replacing the path `name` had.
    ///
    /// Refused with [`Failure::InsideDataDir`] for a path inside the node's data folder.
    Expose {
        /// The name, as [`SocketName`](crate::SocketName) reads it.
        name: String,
        /// The path, absolute.
        path: String,
    },
    /// Stop offering `name`. Refused with [`Failure::NotExposed`] when it isn't offered.
    Unexpose {
        /// The name.
        name: String,
    },
    /// Which sockets does this node offer?
    Exposed,
    /// Join this connection to a new connection to the socket `node` exposes as `name`.
    ///
    /// `node` may be this node. Answered with [`Reply::Forwarding`], after which the connection
    /// is the socket's, or refused with [`Failure::NotInNetwork`], [`Failure::NotMember`],
    /// [`Failure::Unreachable`], [`Failure::Rejected`] (the member doesn't list this node),
    /// [`Failure::DoesNotExpose`] or [`Failure::CouldNotConnect`].
    Forward {
        /// The node, as the 32 bytes of its node ID.
        node: [u8; 32],
        /// The name it exposes.
        name: String,
    },
    /// Offer the TCP address `address` to the members of this node's network as `name`,
    /// replacing what `name` had. Answered with [`Reply::Exposed`].
    ExposeTcp {
        /// The name, as [`SocketName`](crate::SocketName) reads it.
        name: String,
        /// The address, `tcp:<HOST>:<PORT>`, as [`TcpAddress`](crate::TcpAddress) reads it.
        address: String,
    },
    /// [`Request::Ping`], answered with [`Reply::PongWithKeyExchange`], which also says whether
    /// the connection the ping travelled on is post-quantum.
    ///
    /// A request of its own, rather than a field on [`Reply::Pong`], so a command on protocol 10
    /// or earlier still reads the answer to the request it sends.
    PingWithKeyExchange {
        /// The node to ping, as the 32 bytes of its node ID.
        node: [u8; 32],
    },
    /// Which names are exposed in this node's network, and by which nodes?
    ///
    /// Read-only, like [`Request::Resources`]: nothing is dialled to answer it.
    Services,
    /// Which members may run commands on this node? Answered with [`Reply::AcceptedRuns`].
    AcceptRuns,
    /// Let `node` run commands on this node. Refused with [`Failure::NotMember`] for a node that
    /// isn't a member of its network.
    AcceptRunsAdd {
        /// The member, as the 32 bytes of its node ID.
        node: [u8; 32],
    },
    /// Stop letting `node` run commands on this node. Refused with [`Failure::NotAllowedToRun`]
    /// for a node that isn't allowed to.
    AcceptRunsRemove {
        /// The node, as the 32 bytes of its node ID.
        node: [u8; 32],
    },
    /// Run `command` on the member `node`.
    ///
    /// Answered with [`Reply::Running`] once it runs, after which the connection carries the run,
    /// or refused with [`Failure::NotInNetwork`], [`Failure::NotMember`],
    /// [`Failure::Unreachable`], [`Failure::DoesNotAcceptRuns`] or [`Failure::CouldNotStart`].
    Run {
        /// The member, as the 32 bytes of its node ID.
        node: [u8; 32],
        /// The program, then its arguments, as bytes.
        command: Vec<Vec<u8>>,
    },
    /// Run `command` on the member `node` in a copy of a folder, and bring its changes back.
    ///
    /// Answered with [`Reply::SendCopy`] once the member takes the folder, which the command then
    /// sends, or refused as [`Request::Run`] is. Once the copy is there, answered with
    /// [`Reply::RunningHere`] once the command runs, or refused with [`Failure::CouldNotStart`].
    RunHere {
        /// The member, as the 32 bytes of its node ID.
        node: [u8; 32],
        /// The program, then its arguments, as bytes.
        command: Vec<Vec<u8>>,
        /// The folder's `.noosignore`, empty when it has none.
        ignore: Vec<u8>,
    },
    /// Join this connection to a new connection to the socket `node` exposes as `name`, for
    /// `noos connect`, which joins its standard input and output to the join.
    ///
    /// `node` may be this node. Answered with [`Reply::Forwarding`], after which the connection
    /// carries [`ConnectInput`] and [`ConnectOutput`] frames, or refused with the failures
    /// [`Request::Forward`] is.
    Connect {
        /// The node, as the 32 bytes of its node ID.
        node: [u8; 32],
        /// The name it exposes.
        name: String,
    },
    /// Which nodes in this node's network have a name: this node's own, and each member's as it
    /// last gave it.
    ///
    /// Read-only, like [`Request::Network`]: nothing is dialled to answer it.
    Names,
    /// Give this node the name `name`, or clear its name with `None`.
    ///
    /// The node keeps it across restarts, so a name set or cleared stays so and its hostname
    /// doesn't come back, and every member learns it within 10 seconds while both run and can
    /// reach each other, or when it next reaches this node. Answered [`Reply::NameSet`].
    SetName {
        /// The name, as [`NodeName`](crate::NodeName) reads it, or `None` to clear it.
        name: Option<String>,
    },
    /// Whether this node serves the network's services on addresses of their own on this device,
    /// and where. Answered [`Reply::Dns`].
    ///
    /// Read-only, like [`Request::Network`]: nothing is dialled to answer it. See the `dns`
    /// module.
    Dns,
    /// Turn on, with `true`, or off, with `false`, serving the network's services on addresses of
    /// their own on this device, as it may be already.
    ///
    /// The node keeps the choice across restarts. Once it is on, the node listens on each name's
    /// address and port within 10 seconds, and answers DNS queries of the names; turning it off
    /// stops the answering at once, ending the query listeners and the connections they took,
    /// while the streams the name listeners forward stay open. Answered [`Reply::DnsSet`]. See
    /// the `dns` module.
    SetDns {
        /// Whether to serve: `noos dns on` sends `true`, `noos dns off` `false`.
        on: bool,
    },
    /// What is this node's network's name?
    ///
    /// Read-only, like [`Request::Network`]: nothing is dialled to answer it. Refused with
    /// [`Failure::NotInNetwork`] when this node is in no network.
    NetworkName,
    /// Give this node's network the name `name`, or clear its name with `None`.
    ///
    /// The node records the change with a new stamp, keeps it across restarts, and gives it to
    /// every member it reaches, each of which passes it on. Answered [`Reply::NetworkNameSet`],
    /// or refused with [`Failure::NotInNetwork`] in no network, changing nothing.
    SetNetworkName {
        /// The name, as [`NetworkName`](crate::NetworkName) reads it, or `None` to clear it.
        name: Option<String>,
    },
}

/// What a command sends a node during a run, after [`Reply::Running`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum RunInput {
    /// Bytes for the command's stdin.
    Stdin(Vec<u8>),
    /// The command's stdin ends.
    StdinEnd,
    /// A piece of the folder a [`Request::RunHere`] runs in, before it runs.
    Item(crate::folder::Item),
    /// Stop the command, and still bring its changes back.
    Stop,
}

/// What a node sends a command during a run, after [`Reply::Running`]. [`RunOutput::Exited`] and
/// [`RunOutput::Lost`] are the last.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum RunOutput {
    /// Bytes the command wrote to stdout.
    Stdout(Vec<u8>),
    /// Bytes the command wrote to stderr.
    Stderr(Vec<u8>),
    /// The command ended with this exit code, after every byte it wrote.
    Exited(i32),
    /// The connection to the member was lost before the command ended.
    Lost,
    /// The node takes this many more bytes of stdin: what the command sends stdin against, so the
    /// node holds a bounded amount of it, and keeps reading the command's frames. See
    /// [`run`](crate::run#carrying-stdin).
    StdinCredit(u32),
    /// A piece of the changes a [`Request::RunHere`] made, before [`RunOutput::Exited`].
    Item(crate::folder::Item),
}

/// What a command sends a node during a connect, after [`Reply::Forwarding`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ConnectInput {
    /// Bytes for the socket, as this command's standard input gave them.
    Bytes(Vec<u8>),
    /// This command's standard input ended: the socket's side reads its end, and goes on sending
    /// what it has while the command still reads.
    End,
}

/// What a node sends a command during a connect, after [`Reply::Forwarding`].
/// [`ConnectOutput::Closed`] is the last.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ConnectOutput {
    /// Bytes the socket sent.
    Bytes(Vec<u8>),
    /// The socket's side closed, after every byte it sent.
    Closed,
}

/// A reply from [`Node`](crate::Node) to [`Client`](crate::Client).
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Reply {
    /// The node on this socket.
    Hello {
        /// The node's ID, as the 32 bytes of its ed25519 public key.
        node: [u8; 32],
        /// Which protocol this node speaks: [`PROTOCOL_VERSION`].
        protocol: u32,
    },
    /// A [`Request::Shutdown`] was accepted and the node is stopping.
    Shutdown,
    /// An invite was issued, as its `noos1...` ticket string.
    ///
    /// It travels as a string rather than as iroh types so that the socket format is
    /// whatever `noos invite` prints, which is also what a joiner pastes in.
    Invite {
        /// The ticket, exactly as [`Invite`]'s `Display` writes it.
        ///
        /// [`Invite`]: crate::Invite
        ticket: String,
    },
    /// What this node's [`Network`] is, as it has it stored, with what its last dial of each
    /// member saw.
    ///
    /// Nothing is dialled to answer this, and nothing is asked of another node: the members are
    /// the record, and a `route` is what a dial of that member produced this run — `None` for a
    /// member nobody has dialled, or one whose last dial got no answer.
    ///
    /// [`Network`]: crate::Network
    Network {
        /// The network ID as its exact bytes, or `None` when this node is in no network.
        network: Option<[u8; NetworkId::LEN]>,
        /// Every other member, in the order the record holds them.
        members: Vec<ReportedMember>,
    },
    /// A [`Request::Join`] was answered by the node it was sent to, and this node's record
    /// now holds the network and the members it was given.
    Joined,
    /// A member answered a ping, and what the answer arrived over.
    Pong {
        /// Round-trip time, measured by this node on its connection to that member: sending
        /// the ping to receiving the answer.
        ///
        /// Not the socket hop between this node and the command that asked.
        rtt: Duration,
        /// The link the answer travelled on, which only this node's dial could see.
        route: Route,
    },
    /// A request was refused, by this node or by the node it was dialled for.
    ///
    /// [`Client`]`::join` turns this back into the matching [`Error`] variant, which is
    /// how `noos join` can say "already in a network" and "that node refused the code"
    /// differently.
    ///
    /// [`Error`]: crate::Error
    Failed(Failure),
    /// A [`Request::Leave`] is done: the members this node could reach were told, and the
    /// network is forgotten.
    Left,
    /// This node's hardware, and each member's as it last gave it.
    Resources {
        /// This node's own, read when it started.
        hardware: Hardware,
        /// Every other member, sorted by node ID.
        members: Vec<ReportedHardware>,
    },
    /// A [`Request::Remove`] is done: this node no longer takes that member.
    Removed,
    /// This node's usage, and each member's as it last gave it.
    Usage {
        /// This node's own, as it last measured it.
        usage: Usage,
        /// Every other member, sorted by node ID.
        members: Vec<ReportedUsage>,
    },
    /// A [`Request::Expose`] is done.
    Exposed,
    /// A [`Request::Unexpose`] is done.
    Unexposed,
    /// The sockets this node offers, ordered by name.
    Sockets {
        /// Each name with its path.
        sockets: Vec<ReportedSocket>,
    },
    /// A [`Request::Forward`] is joined: from here on, the connection carries the socket's
    /// bytes, and no more frames. A [`Request::Connect`] is joined too, and from here on the
    /// connection carries [`ConnectInput`] and [`ConnectOutput`] frames.
    Forwarding,
    /// A member answered a [`Request::PingWithKeyExchange`]: [`Reply::Pong`], and the key
    /// exchange of the connection it travelled on.
    PongWithKeyExchange {
        /// As in [`Reply::Pong`].
        rtt: Duration,
        /// As in [`Reply::Pong`].
        route: Route,
        /// Whether that connection agreed its keys with X25519MLKEM768.
        post_quantum: bool,
    },
    /// The names exposed in this node's network: its own, and each member's as it last gave
    /// them.
    Services {
        /// Ordered by name.
        services: Vec<ReportedService>,
    },
    /// The members this node lets run commands on it, ordered as their IDs are written.
    AcceptedRuns {
        /// Each as the 32 bytes of its node ID.
        nodes: Vec<[u8; 32]>,
    },
    /// A [`Request::AcceptRunsAdd`] or [`Request::AcceptRunsRemove`] is done.
    AcceptRunsChanged,
    /// A [`Request::Run`] runs: from here on, the connection carries [`RunInput`] and
    /// [`RunOutput`] frames.
    Running,
    /// The member a [`Request::RunHere`] is for takes the folder: send it.
    SendCopy,
    /// A [`Request::RunHere`] runs, as the run with this ID in the member's `runs.log`: from here
    /// on, the connection carries [`RunInput`] and [`RunOutput`] frames.
    RunningHere {
        /// The run's ID.
        run: [u8; 8],
    },
    /// The nodes in this node's network that have a name, ordered by node ID: this node's own,
    /// and each member's as it last gave it.
    Names {
        /// Each node with its name.
        nodes: Vec<ReportedNode>,
    },
    /// A [`Request::SetName`] is done: the name is kept, and the members are being told.
    NameSet,
    /// Whether this node serves the network's services on addresses of their own, and where.
    ///
    /// One entry for each name [`Request::Services`] lists with a port, in its order: the name,
    /// the address the name has on this device, its port, and whether the node listens there
    /// now. No entries while DNS is off. See the `dns` module.
    Dns {
        /// Whether DNS is on: `noos dns on` turns it on, `noos dns off` off.
        on: bool,
        /// The loopback address and port the node answers DNS queries on, over UDP and TCP,
        /// while DNS is on, as it read it when it started: shown as it was given.
        address: String,
        /// Whether the node answers DNS queries on `address` now, over both UDP and TCP, on
        /// every address its host stands for.
        answering: bool,
        /// Ordered by name.
        services: Vec<ReportedDnsService>,
    },
    /// A [`Request::SetDns`] is done: the choice is kept across restarts, and the node is
    /// listening on, or has stopped listening on, the names' addresses within 10 seconds.
    DnsSet,
    /// What this node's network's name is, as it has it stored: the latest change to it, made
    /// here or taken from a member, or `None` when the network has no name.
    NetworkName {
        /// The name, as [`NetworkName`](crate::NetworkName) reads it, or `None` for none.
        name: Option<String>,
    },
    /// A [`Request::SetNetworkName`] is done: the change is kept, and the members are being told.
    NetworkNameSet,
}

/// One name in a [`Reply::Dns`]: a name served on an address of its own on this device.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedDnsService {
    /// The name.
    pub(crate) name: String,
    /// The address the name has on this device, as its four bytes in order, its own for good.
    pub(crate) address: [u8; 4],
    /// The port the name is exposed at.
    pub(crate) port: u16,
    /// Whether the node listens on the address and port now.
    pub(crate) listening: bool,
}

/// One named node in a [`Reply::Names`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedNode {
    /// The node, as the 32 bytes of its node ID.
    pub(crate) node: [u8; 32],
    /// Its name, as [`NodeName`](crate::NodeName) reads it.
    pub(crate) name: String,
}

/// One name in a [`Reply::Services`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedService {
    /// The name.
    pub(crate) name: String,
    /// The `<PORT>` of the TCP address it is exposed at, when it is exposed at one.
    pub(crate) port: Option<u16>,
    /// The nodes that expose it, as the 32 bytes of each node ID, ordered by node ID.
    pub(crate) nodes: Vec<[u8; 32]>,
}

/// One socket in a [`Reply::Sockets`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedSocket {
    /// The name it is offered under.
    pub(crate) name: String,
    /// Its path, absolute, or its TCP address as it was given, `tcp:<HOST>:<PORT>`: an absolute
    /// path never starts with `tcp:`.
    pub(crate) path: String,
}

/// One member in a [`Reply::Usage`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedUsage {
    /// The member, as the 32 bytes of its node ID.
    pub(crate) node: [u8; 32],
    /// What it gave this node in the last 30 seconds, or an unknown usage.
    pub(crate) usage: Usage,
}

/// One member in a [`Reply::Resources`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedHardware {
    /// The member, as the 32 bytes of its node ID.
    pub(crate) node: [u8; 32],
    /// What it last gave this node, or `None` when it has given nothing since it last
    /// joined.
    pub(crate) hardware: Option<Hardware>,
}

/// One member in a [`Reply::Network`]: who it is, and what a dial of it last saw.
///
/// The node ID travels as bytes for the same reason every other ID here does: the socket
/// carries plain values, and [`Client`](crate::Client) turns them back into the types it
/// reports.
///
/// [`Route`]: crate::Route
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReportedMember {
    /// The member, as the 32 bytes of its node ID.
    pub(crate) node: [u8; 32],
    /// How a link to this member travelled, or `None` when no dial of it produced an answer.
    ///
    /// [`None`]: Option::None
    pub(crate) route: Option<Route>,
}

/// Why a request failed, as the node reports it.
///
/// Every one of these names the node the CLI should blame, or none, because a person
/// reading `noos join` has to be able to tell "we are already in a network", "that node
/// refused the code" and "that node never answered" apart. A failure with no shape of its
/// own travels as the message the node would have printed.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Failure {
    /// This node is in a network already, which is what answers a [`Request::Join`] when
    /// this node is in one: nobody is dialled to find out.
    AlreadyInNetwork {
        /// The network this node is in, as its exact bytes.
        network: [u8; NetworkId::LEN],
    },
    /// A node refused something this node asked for.
    Rejected {
        /// The node that refused.
        node: [u8; 32],
        /// What it said about why, which is never empty.
        reason: String,
    },
    /// A node could not be reached at all: not running, or no longer on the address we
    /// have for it.
    Unreachable {
        /// The node that did not answer.
        node: [u8; 32],
        /// What the dial failed on.
        reason: String,
    },
    /// A node gave up on a request because it ran out of the time it allows itself for one.
    ///
    /// Different from [`Failure::Unreachable`], which is a request that never got a connection
    /// at all: this one had a connection and no answer on it. The duration is the node's own
    /// limit for that request ([`Config::join_limit`](crate::Config::join_limit) for a join,
    /// [`Config::ping_limit`](crate::Config::ping_limit) for a ping), so the CLI reports how
    /// long the node waited rather than how long it stopped listening.
    ///
    /// [`Failure::Unreachable`]: Failure::Unreachable
    Timeout {
        /// How long this node waited before it gave up on the request.
        after: Duration,
    },
    /// A failure with no shape of its own, as the node said it.
    Io { message: String },
    /// This node does not list `node` in its network, so it refused to act on that ID at all.
    ///
    /// The node saying no here is *this* one, and it said no before dialling anyone, which is
    /// what makes it different from [`Failure::Rejected`]: there, a node this node dialled
    /// answered and refused.
    ///
    /// It is the last variant so that every failure a version 3 node could send keeps the
    /// number a version 3 client reads it at.
    ///
    /// [`Failure::Rejected`]: Failure::Rejected
    NotMember {
        /// The node this node does not trust.
        node: [u8; 32],
    },
    /// This node is in no network, which is what answers a [`Request::Leave`] then: there is
    /// nothing to leave, and nothing was changed.
    NotInNetwork,
    /// A [`Request::Remove`] named this node itself, which leaves rather than being removed.
    RemoveSelf,
    /// The inviter refused a join because this node was removed from its network.
    Removed {
        /// The inviter.
        node: [u8; 32],
    },
    /// A [`Request::Expose`] named a path inside the node's data folder.
    InsideDataDir {
        /// The path, absolute.
        path: String,
    },
    /// A [`Request::Unexpose`] named a name this node doesn't expose.
    NotExposed {
        /// The name.
        name: String,
    },
    /// The node a [`Request::Forward`] was for doesn't expose that name.
    DoesNotExpose {
        /// The node.
        node: [u8; 32],
        /// The name.
        name: String,
    },
    /// The node a [`Request::Forward`] was for exposes that name, and couldn't connect to it.
    CouldNotConnect {
        /// The node.
        node: [u8; 32],
        /// The name.
        name: String,
    },
    /// The member a [`Request::Run`] was for doesn't let this node run commands on it.
    DoesNotAcceptRuns {
        /// The member.
        node: [u8; 32],
    },
    /// The member a [`Request::Run`] was for lets this node run commands, and couldn't start it.
    CouldNotStart {
        /// The member.
        node: [u8; 32],
    },
    /// A [`Request::AcceptRunsRemove`] named a node this node doesn't let run commands on it.
    NotAllowedToRun {
        /// The node.
        node: [u8; 32],
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frames `noos stop` depends on, byte for byte.
    ///
    /// `noos stop` connects (`Hello`) and asks the node to stop (`Shutdown`), and it has to
    /// work on a node an older `noos` started, which reads these at the bytes it always has.
    /// Moving a variant, or giving one of these a field, would turn `noos stop` into a request
    /// that node cannot read.
    #[test]
    fn the_requests_noos_stop_sends_keep_their_bytes() {
        let bytes = |message: &Request| postcard::to_allocvec(message).expect("encodes");

        assert_eq!(bytes(&Request::Hello), [0]);
        assert_eq!(bytes(&Request::Shutdown), [1]);
    }

    /// The answers `noos stop` reads, byte for byte, for the same reason.
    #[test]
    fn the_replies_noos_stop_reads_keep_their_bytes() {
        let bytes = |message: &Reply| postcard::to_allocvec(message).expect("encodes");

        let hello = bytes(&Reply::Hello {
            node: [7; 32],
            protocol: 1,
        });
        let mut expected = vec![0];
        expected.extend([7; 32]);
        expected.push(1);
        assert_eq!(
            hello, expected,
            "variant 0, the 32 key bytes, then a varint"
        );

        assert_eq!(bytes(&Reply::Shutdown), [1]);
    }

    /// The ping a command on protocol 10 sends, and the pong it reads, byte for byte: a node on
    /// this version still answers it as that command expects.
    #[test]
    fn the_ping_and_pong_of_protocol_10_keep_their_bytes() {
        let request = postcard::to_allocvec(&Request::Ping { node: [7; 32] }).expect("encodes");
        let mut expected = vec![5];
        expected.extend([7; 32]);
        assert_eq!(request, expected, "variant 5, then the 32 key bytes");

        let pong = postcard::to_allocvec(&Reply::Pong {
            rtt: Duration::from_millis(1),
            route: Route::Relayed,
        })
        .expect("encodes");
        assert_eq!(
            pong,
            [5, 0, 0xc0, 0x84, 0x3d, 1],
            "variant 5, the seconds and nanoseconds, then the route",
        );
    }
}
