//! Errors returned by this crate.

use std::{io, path::PathBuf};

use thiserror::Error;

use crate::{NetworkId, NodeId};

/// Result alias used by this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong when talking to a node.
///
/// The variants say where a request failed:
/// - the local node is not there ([`Error::NodeNotRunning`]);
/// - the input was not a valid ID, network ID, or invite;
/// - the local node refused because of its own state ([`Error::AlreadyInNetwork`],
///   [`Error::NotInNetwork`], [`Error::NotMember`]), before anything was sent;
/// - a node that *is* reachable refused us ([`Error::Rejected`]).
#[derive(Debug, Error)]
pub enum Error {
    /// No node answers on the local socket: the socket file is missing, or nothing
    /// is listening on it (a stale socket left by a dead node).
    ///
    /// Start the node with `noos daemon`.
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
    /// A node we dialed refused the request: the invite secret we presented was
    /// unknown, wrong, or already spent, or the node refused the request for a
    /// reason of its own.
    #[error("node {} rejected this request", .node.fmt_short())]
    Rejected {
        /// The node that refused.
        node: NodeId,
        /// Short reason the remote node reported, if it gave one.
        reason: String,
    },
    /// This node will not act on a node ID that is not a member of its network.
    ///
    /// The other node may be running and perfectly reachable; it is simply not in
    /// this node's network, either because it was never invited or because it left.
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
    /// `leave` was refused: this node is not in a network, so there is nothing to
    /// leave.
    #[error("this node is not in a network")]
    NotInNetwork,
    /// A connect or a request did not finish in time.
    #[error("timed out after {after:?}")]
    Timeout {
        /// How long we waited before giving up.
        after: std::time::Duration,
    },
    /// Reading or writing files and sockets failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}
