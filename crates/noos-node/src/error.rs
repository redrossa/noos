//! Errors returned by this crate.

use std::{io, path::PathBuf};

use thiserror::Error;

use crate::{NetworkId, NodeId};

/// Result alias used by this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong when talking to a node.
///
/// The variants say where a request failed:
/// - the local node is not there ([`Error::NodeNotRunning`]), or could not be started
///   ([`Error::AlreadyRunning`], [`Error::DaemonFailedToStart`]);
/// - the settings it was started from are not usable ([`Error::MissingDataDir`],
///   [`Error::InvalidNetworkMode`], [`Error::InvalidTreeAddress`], [`Error::Endpoint`],
///   [`Error::CouldNotListen`]);
/// - the input was not a valid ID, network ID, or invite;
/// - the local node refused because of its own state ([`Error::AlreadyInNetwork`],
///   [`Error::NotInNetwork`], [`Error::NotMember`]), before anything was sent;
/// - a node that answered refused us ([`Error::Rejected`]), or never answered at all
///   ([`Error::Unreachable`]);
/// - a request or a connect that ran out of the time it was allowed ([`Error::Timeout`]).
#[derive(Debug, Error)]
pub enum Error {
    /// No node answers on the local socket: the socket file is missing, or nothing
    /// is listening on it (a stale socket left by a dead node, or any other file there).
    ///
    /// Start the node with `noos start`.
    #[error("no node is running on {}", .socket.display())]
    NodeNotRunning {
        /// Local socket the CLI tried to connect to.
        socket: PathBuf,
    },
    /// A string was not a node ID.
    #[error("invalid node id {:?}", .input)]
    InvalidNodeId {
        /// The rejected string.
        input: String,
        /// Why iroh rejected it, e.g. bad length or not a valid public key.
        #[source]
        source: iroh::KeyParsingError,
    },
    /// A string was not an invite: wrong prefix, bad base32, or bad ticket contents.
    #[error("invalid invite: {0}")]
    InvalidInvite(#[from] iroh_tickets::ParseError),
    /// A string was not a network ID: wrong length, or not hex.
    #[error("invalid network id {:?}", .input)]
    InvalidNetworkId {
        /// The rejected string.
        input: String,
    },
    /// `NOOS_NETWORK` was set to something other than `local`.
    ///
    /// Unset means n0's relays and address lookup, so only `local` needs a name.
    #[error("invalid network mode {:?} in NOOS_NETWORK (only \"local\" is accepted)", .value)]
    InvalidNetworkMode {
        /// The rejected value.
        value: String,
    },
    /// `NOOS_9P_ADDRESS` was set to something other than a loopback address, `<HOST>:<PORT>`.
    #[error("NOOS_9P_ADDRESS is '{value}'; it takes a loopback address such as 127.0.0.1:5640")]
    InvalidTreeAddress {
        /// The rejected value.
        value: String,
    },
    /// `NOOS_DNS_ADDRESS` was set to something other than a loopback address, `<HOST>:<PORT>`, as
    /// `NOOS_9P_ADDRESS` takes it.
    #[error("NOOS_DNS_ADDRESS is '{value}'; it takes a loopback address such as 127.0.0.1:5380")]
    InvalidDnsAddress {
        /// The rejected value.
        value: String,
    },
    /// A node couldn't listen on the address in `NOOS_9P_ADDRESS`: something else listens there,
    /// say. The node doesn't start.
    #[error("could not listen on {address}")]
    CouldNotListen {
        /// The address, as it was given.
        address: crate::TreeAddress,
    },
    /// `NOOS_TEST_RUN_KEEP`, for tests, is set to something other than a whole number of
    /// seconds.
    #[error("NOOS_TEST_RUN_KEEP is '{value}'; it takes a whole number of seconds")]
    InvalidRunKeep {
        /// The rejected value.
        value: String,
    },
    /// `NOOS_TEST_DNS_ADDRESSES`, for tests, is set to something other than an IPv4 loopback
    /// address, written as four decimal numbers such as `127.0.0.1`.
    #[error(
        "NOOS_TEST_DNS_ADDRESSES is '{value}'; it takes an IPv4 loopback address such as 127.77.0.1"
    )]
    InvalidDnsAddresses {
        /// The rejected value.
        value: String,
    },
    /// No data directory could be worked out: `NOOS_HOME` is unset and none of the
    /// variables the platform's default comes from is set: `XDG_DATA_HOME` and `HOME` on
    /// Linux and macOS, `LOCALAPPDATA` on Windows.
    #[error(
        "no data directory: set NOOS_HOME, or {} for a default",
        .platform.default_dir_vars()
    )]
    MissingDataDir {
        /// The platform whose defaults were looked for.
        platform: crate::Platform,
    },
    /// A node we dialed refused the request: the invite secret we presented was
    /// unknown, wrong, or already spent, or the node refused the request for a
    /// reason of its own.
    ///
    /// The words say only that it was refused, never which of those it was: a node answers
    /// a wrong code, a spent one and an expired one the same way, so that trying a code
    /// cannot find out how close a guess came.
    #[error("node {} rejected this request: {}", .node.fmt_short(), .reason)]
    Rejected {
        /// The node that refused.
        node: NodeId,
        /// Short reason the remote node reported.
        reason: String,
    },
    /// A node could not be reached at all: it is not running, or it is no longer on the
    /// address this node has for it.
    ///
    /// Different from [`Error::Rejected`], which is a node that answered and said no. Only
    /// the address matters here: a node ID is not something to look up, so a member that
    /// moved is unreachable until a member that knows it now says where it is. Giving up on
    /// a dial that answered nothing is the same failure, because nothing answered it either.
    ///
    /// [`Error::Rejected`]: Error::Rejected
    #[error("node {} could not be reached: {}", .node.fmt_short(), .reason)]
    Unreachable {
        /// The node nothing answered on.
        node: NodeId,
        /// What the dial failed on.
        reason: String,
    },
    /// This node will not act on a node ID that is not a member of its network.
    ///
    /// The other node may be running and perfectly reachable; it is simply not in
    /// this node's network, either because it was never invited or because it left. This node
    /// refuses on its own record, before dialling anyone, because dialling a stranger to find out
    /// what it is would be acting on an ID it has no reason to trust.
    ///
    /// The opposite of this is [`Error::Rejected`]: a member this node dialled, refusing because
    /// *its* copy of the network does not list this node.
    ///
    /// [`Error::Rejected`]: Error::Rejected
    #[error("node {} is not a member of this node's network", .node.fmt_short())]
    NotMember {
        /// The node this node does not trust.
        node: NodeId,
    },
    /// `join` was refused by this node before it contacted the inviter: it is
    /// already in a network, and a node is in at most one.
    ///
    /// Run `noos leave` first.
    #[error("this node is already in network {}", .network.fmt_short())]
    AlreadyInNetwork {
        /// The network this node is already in.
        network: NetworkId,
    },
    /// `leave` or `remove` was refused: this node is not in a network, so there is nothing to
    /// leave or remove from.
    #[error("this node is not in a network")]
    NotInNetwork,
    /// `remove` was asked to remove this node itself, which is what `leave` is for.
    #[error("this node can't remove itself; run noos leave")]
    RemoveSelf,
    /// `join` was refused by the inviter because this node was removed from the inviter's
    /// network: a removal is permanent for a node ID.
    #[error("node {} refused this node: it was removed from that network", .node.fmt_short())]
    Removed {
        /// The inviter, which knows of the removal.
        node: NodeId,
    },
    /// Another node already owns this data directory: it holds `<data_dir>/node.lock`,
    /// so a second node there would share one secret key and one socket.
    ///
    /// Run the command against the node that is already running, or start one in a
    /// different `NOOS_HOME`.
    #[error("a node is already running in {}", .data_dir.display())]
    AlreadyRunning {
        /// The data directory the other node owns.
        data_dir: PathBuf,
    },
    /// A node this command started in the background never answered on its socket.
    ///
    /// The reason it could not start is in its own output, which went to `log`.
    #[error("the node failed to start; see {}", .log.display())]
    DaemonFailedToStart {
        /// Where the node it started wrote its output: `<data_dir>/node.log`.
        log: PathBuf,
    },
    /// The node's iroh endpoint could not be bound.
    #[error("failed to bind this node's endpoint")]
    Endpoint {
        /// Why iroh refused to bind it.
        #[source]
        source: iroh::endpoint::BindError,
    },
    /// A connect or a request did not finish in time.
    ///
    /// For `join` and `ping` this is the node's own limit running out *after* it reached the
    /// node it dialled: a connection was opened and nothing was answered on it. A dial that never
    /// got a connection is [`Error::Unreachable`] instead, and the difference is worth stating
    /// because one says the node is not there and the other says it is not answering. The
    /// duration is what *the node* waited — [`Config::join_limit`](crate::Config::join_limit) or
    /// [`Config::ping_limit`](crate::Config::ping_limit) — not what the command was willing to.
    ///
    /// The other timeouts here are a request to the local node that its own node never answered,
    /// which means the node is wedged rather than that a member is.
    ///
    /// [`Error::Unreachable`]: Error::Unreachable
    #[error("timed out after {after:?}")]
    Timeout {
        /// How long we waited before giving up.
        after: std::time::Duration,
    },
    /// The local node runs an older version of noos, which cannot answer this request.
    #[error(
        "the node runs an older version of noos (protocol {protocol}); restart it with noos stop \
         and noos start"
    )]
    NodeOutdated {
        /// The protocol version the node said it speaks.
        protocol: u32,
    },
    /// A string was not a socket name: 1 to 32 lowercase ASCII letters, digits and `-`,
    /// starting with a letter.
    #[error(
        "invalid name {:?}: use 1 to 32 lowercase letters, digits and -, starting with a letter",
        .input
    )]
    InvalidSocketName {
        /// The rejected string.
        input: String,
    },
    /// A string was not a node name: 1 to 32 lowercase ASCII letters, digits and `-`, not starting
    /// or ending with `-`. What `noos name <NAME>` prints for a name that isn't valid.
    #[error(
        "'{input}' is not a valid name; it takes 1 to 32 lowercase letters, digits and -, not \
         starting or ending with -"
    )]
    InvalidNodeName {
        /// The rejected string.
        input: String,
    },
    /// A string was not a network name: 1 to 32 lowercase ASCII letters, digits and `-`, not
    /// starting or ending with `-`, as a node name is. What `noos net name <NAME>` prints for a
    /// name that isn't valid, in the same words as [`Error::InvalidNodeName`].
    #[error(
        "'{input}' is not a valid name; it takes 1 to 32 lowercase letters, digits and -, not \
         starting or ending with -"
    )]
    InvalidNetworkName {
        /// The rejected string.
        input: String,
    },
    /// A string starting with `tcp:` was not a TCP address of the form `tcp:<HOST>:<PORT>`.
    #[error(
        "invalid address {:?}: use tcp:<HOST>:<PORT>, with <HOST> an IPv4 address, an IPv6 address in brackets or localhost, and <PORT> 1 to 65535",
        .input
    )]
    InvalidTcpAddress {
        /// The rejected string.
        input: String,
    },
    /// `expose` was refused: the path is inside the node's data folder, which holds the
    /// sockets that control the node.
    #[error("{} is inside the node's data folder", .path.display())]
    InsideDataDir {
        /// The path, absolute.
        path: PathBuf,
    },
    /// `unexpose` was refused: this node doesn't expose that name.
    #[error("{name} is not exposed")]
    NotExposed {
        /// The name asked for.
        name: crate::SocketName,
    },
    /// A forward was refused: the node it was for doesn't expose that name, or doesn't
    /// speak the protocol at all.
    #[error("{node} does not expose {name}")]
    DoesNotExpose {
        /// The node that was asked.
        node: NodeId,
        /// The name asked for.
        name: crate::SocketName,
    },
    /// A forward was refused: the node exposes that name, but couldn't connect to its socket,
    /// or won't because the socket leads into its data folder.
    #[error("{node} could not connect to {name}")]
    CouldNotConnect {
        /// The node that was asked.
        node: NodeId,
        /// The name asked for.
        name: crate::SocketName,
    },
    /// A run was refused by the member it was for: it doesn't allow this node to run commands on
    /// it, doesn't count this node as a member, or runs a noos from before `noos run`.
    #[error("{node} does not accept noos run from this node")]
    DoesNotAcceptRuns {
        /// The member that refused.
        node: NodeId,
    },
    /// The member a run was for allows it, and couldn't start the command: there is no such
    /// program there, say.
    #[error("{node} could not start the command")]
    CouldNotStart {
        /// The member that was asked.
        node: NodeId,
    },
    /// `accept-runs remove` was refused: this node doesn't allow that node to run commands on it.
    #[error("{node} is not allowed to run commands on this node")]
    NotAllowedToRun {
        /// The node named.
        node: NodeId,
    },
    /// A run in a copy of a folder didn't start: this path in the folder can't be read, or it is
    /// a folder that can't be written to, so its changes couldn't be brought back. The first such
    /// path, in byte order.
    #[error("could not copy {}", .path.display())]
    CouldNotCopy {
        /// The path, absolute.
        path: PathBuf,
    },
    /// A run in a copy of a folder ended, and this change it made couldn't be written back into
    /// the folder. The changes before it, in byte order, were brought back, and none after it.
    #[error(
        "could not bring back {}; the changes after it were not brought back either",
        .path.display()
    )]
    CouldNotBringBack {
        /// The path, absolute.
        path: PathBuf,
    },
    /// Reading or writing files and sockets failed.
    ///
    /// This is also what a [`Config::network_path`](crate::Config::network_path) this
    /// build cannot read gives: a record of an unknown version, or one that is not a
    /// record at all. It is an error rather than an empty network, because a node that
    /// quietly started over would stop trusting members it had.
    #[error(transparent)]
    Io(#[from] io::Error),
}
