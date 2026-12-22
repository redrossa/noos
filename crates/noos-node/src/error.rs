use std::{io, path::PathBuf};

use thiserror::Error;

use crate::{NetworkId, NodeId};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("no node is running on {}", .socket.display())]
    NodeNotRunning { socket: PathBuf },
    #[error("invalid node id {:?}", .input)]
    InvalidNodeId {
        input: String,
        #[source]
        source: iroh::KeyParsingError,
    },
    #[error("invalid invite: {0}")]
    InvalidInvite(#[from] iroh_tickets::ParseError),
    #[error("invalid network id {:?}", .input)]
    InvalidNetworkId { input: String },
    #[error("invalid network mode {:?} in NOOS_NETWORK (only \"local\" is accepted)", .value)]
    InvalidNetworkMode { value: String },
    #[error("NOOS_9P_ADDRESS is '{value}'; it takes a loopback address such as 127.0.0.1:5640")]
    InvalidTreeAddress { value: String },
    #[error("NOOS_DNS_ADDRESS is '{value}'; it takes a loopback address such as 127.0.0.1:5380")]
    InvalidDnsAddress { value: String },
    #[error("could not listen on {address}")]
    CouldNotListen { address: crate::TreeAddress },
    #[error("NOOS_TEST_RUN_KEEP is '{value}'; it takes a whole number of seconds")]
    InvalidRunKeep { value: String },
    #[error(
        "NOOS_TEST_NETWORK_NAME_HOLD is '{value}'; it takes the number of a network this node \
         has been in since it started, counted from 1"
    )]
    InvalidNetworkNameHold { value: String },
    #[error(
        "NOOS_TEST_DNS_ADDRESSES is '{value}'; it takes an IPv4 loopback address such as 127.77.0.1"
    )]
    InvalidDnsAddresses { value: String },
    #[error(
        "no data directory: set NOOS_HOME, or {} for a default",
        .platform.default_dir_vars()
    )]
    MissingDataDir { platform: crate::Platform },
    #[error("node {} rejected this request: {}", .node.fmt_short(), .reason)]
    Rejected { node: NodeId, reason: String },
    #[error("node {} could not be reached: {}", .node.fmt_short(), .reason)]
    Unreachable { node: NodeId, reason: String },
    #[error("node {} is not a member of this node's network", .node.fmt_short())]
    NotMember { node: NodeId },
    #[error("this node is already in network {}", .network.fmt_short())]
    AlreadyInNetwork { network: NetworkId },
    #[error("this node is not in a network")]
    NotInNetwork,
    #[error("this node can't remove itself; run noos leave")]
    RemoveSelf,
    #[error("node {} refused this node: it was removed from that network", .node.fmt_short())]
    Removed { node: NodeId },
    #[error("a node is already running in {}", .data_dir.display())]
    AlreadyRunning { data_dir: PathBuf },
    #[error("the node failed to start; see {}", .log.display())]
    DaemonFailedToStart { log: PathBuf },
    #[error("failed to bind this node's endpoint")]
    Endpoint {
        #[source]
        source: iroh::endpoint::BindError,
    },
    #[error("timed out after {after:?}")]
    Timeout { after: std::time::Duration },
    #[error(
        "the node runs an older version of noos (protocol {protocol}); restart it with noos stop \
         and noos start"
    )]
    NodeOutdated { protocol: u32 },
    #[error(
        "invalid name {:?}: use 1 to 32 lowercase letters, digits and -, starting with a letter",
        .input
    )]
    InvalidSocketName { input: String },
    #[error(
        "'{input}' is not a valid name; it takes 1 to 32 lowercase letters, digits and -, not \
         starting or ending with -"
    )]
    InvalidNodeName { input: String },
    #[error(
        "'{input}' is not a valid name; it takes 1 to 32 lowercase letters, digits and -, not \
         starting or ending with -"
    )]
    InvalidNetworkName { input: String },
    #[error(
        "invalid address {:?}: use tcp:<HOST>:<PORT>, with <HOST> an IPv4 address, an IPv6 address in brackets or localhost, and <PORT> 1 to 65535",
        .input
    )]
    InvalidTcpAddress { input: String },
    #[error("{} is inside the node's data folder", .path.display())]
    InsideDataDir { path: PathBuf },
    #[error("{name} is not exposed")]
    NotExposed { name: crate::SocketName },
    #[error("{node} does not expose {name}")]
    DoesNotExpose {
        node: NodeId,
        name: crate::SocketName,
    },
    #[error("{node} could not connect to {name}")]
    CouldNotConnect {
        node: NodeId,
        name: crate::SocketName,
    },
    #[error("{node} does not accept noos run from this node")]
    DoesNotAcceptRuns { node: NodeId },
    #[error("{node} could not start the command")]
    CouldNotStart { node: NodeId },
    #[error("{node} is not allowed to run commands on this node")]
    NotAllowedToRun { node: NodeId },
    #[error("could not copy {}", .path.display())]
    CouldNotCopy { path: PathBuf },
    #[error(
        "could not bring back {}; the changes after it were not brought back either",
        .path.display()
    )]
    CouldNotBringBack { path: PathBuf },
    #[error(transparent)]
    Io(#[from] io::Error),
}
