//! The CLI side: requests to the local node over its Unix socket.

use std::path::PathBuf;

use crate::{Config, Invite, Network, NodeId, Pong, Result};

/// A client for the local node.
///
/// Every `noos` command is one method here: the CLI parses arguments, calls a
/// method, and prints the result. Each method sends a framed request to the node
/// on [`Config::socket_path`] and waits for its reply, so the CLI never holds a
/// connection to a remote node and needs no keys of its own.
///
/// [`Client::connect`] fails with [`crate::Error::NodeNotRunning`] if no node is
/// serving the socket, which is how the CLI reports "start `noos daemon` first".
/// Requests that take too long fail with [`crate::Error::Timeout`].
///
/// [`crate::Error::NodeNotRunning`]: crate::Error::NodeNotRunning
/// [`crate::Error::Timeout`]: crate::Error::Timeout
#[derive(Debug)]
pub struct Client {
    /// The local node socket this client talks to.
    ///
    /// TODO: the framed connection itself lives next to this once the request
    /// protocol is defined.
    socket_path: PathBuf,
}

impl Client {
    /// Connect to the node configured by `config`.
    ///
    /// Fails with [`crate::Error::NodeNotRunning`] when the socket does not exist
    /// or nothing is listening on it.
    ///
    /// [`crate::Error::NodeNotRunning`]: crate::Error::NodeNotRunning
    #[allow(clippy::unused_async)]
    pub async fn connect(config: &Config) -> Result<Client> {
        todo!(
            "connect to {}, mapping a missing or unanswered socket to \
             Error::NodeNotRunning (start `noos daemon`)",
            config.socket_path.display(),
        )
    }

    /// Ask the local node for a new invite to its network (`noos invite`).
    ///
    /// Any member may invite, not only the node that formed the network. A node in
    /// no network may invite too: if the invite is accepted, that is how the
    /// network forms.
    ///
    /// The invite is single-use: the node remembers the secret it issued and only
    /// accepts it once.
    #[allow(clippy::unused_async)]
    pub async fn invite(&mut self) -> Result<Invite> {
        todo!(
            "send an invite request to the node on {} and return the ticket it issues",
            self.socket_path.display(),
        )
    }

    /// Ask the local node to join the network of the invite's node (`noos join`).
    ///
    /// The local node dials the inviter with the invite's address and presents the
    /// secret. The inviter checks it, then sends the joiner the network ID and its
    /// full member list, and announces the new member to every member it can reach.
    /// If the inviter is in no network yet, this forms one containing both nodes.
    ///
    /// Fails with [`crate::Error::AlreadyInNetwork`] if this node is already in a
    /// network, which it reports before contacting the inviter, and with
    /// [`crate::Error::Rejected`] if the inviter does not accept the secret,
    /// including when the invite was already used.
    ///
    /// [`crate::Error::AlreadyInNetwork`]: crate::Error::AlreadyInNetwork
    /// [`crate::Error::Rejected`]: crate::Error::Rejected
    #[allow(clippy::unused_async)]
    pub async fn join(&mut self, invite: &Invite) -> Result<()> {
        todo!(
            "refuse locally if this node is already in a network, otherwise dial node {} \
             with the invite's address, present its secret, store the network ID and \
             member list the inviter sends back, and report Error::Rejected if the \
             secret is refused",
            invite.node_id().fmt_short(),
        )
    }

    /// Stop this node's membership in its network (`noos leave`).
    ///
    /// The node announces that it is leaving to every member it can reach, then
    /// forgets the network: its network ID and member list are gone from its state.
    /// It keeps its secret key, so its [`NodeId`](crate::NodeId) is unchanged and it
    /// can be invited again later.
    ///
    /// A member that is offline when this node leaves still holds this node in its
    /// own list; the removal reaches it when they next sync, because removals are
    /// recorded as markers rather than deleted.
    ///
    /// Fails with [`crate::Error::NotInNetwork`] if this node is in no network.
    ///
    /// [`crate::Error::NotInNetwork`]: crate::Error::NotInNetwork
    #[allow(clippy::unused_async)]
    pub async fn leave(&mut self) -> Result<()> {
        todo!(
            "send a leave request to the node on {}: announce the departure to every \
             reachable member, then forget the network and its members",
            self.socket_path.display(),
        )
    }

    /// Ask the local node for its network (`noos net`).
    ///
    /// [`Network::network`](crate::Network::network) is `None` when this node is in
    /// no network. [`Network::members`](crate::Network::members) lists every other
    /// member of it, each with its current link state: a member listed with
    /// `connection: None` is trusted but not connected right now.
    #[allow(clippy::unused_async)]
    pub async fn net(&mut self) -> Result<Network> {
        todo!(
            "send a net request to the node on {} and return its network ID, its \
             members, and the route of any link open to each right now",
            self.socket_path.display(),
        )
    }

    /// Ask the local node to ping another node (`noos ping`).
    ///
    /// This node refuses to ping a node that is not a member of its network with
    /// [`crate::Error::NotMember`]. A member is dialled on demand: one that cannot
    /// be reached, or that does not answer in time, gives [`crate::Error::Timeout`].
    ///
    /// [`crate::Error::NotMember`]: crate::Error::NotMember
    /// [`crate::Error::Timeout`]: crate::Error::Timeout
    #[allow(clippy::unused_async)]
    pub async fn ping(&mut self, node: NodeId) -> Result<Pong> {
        todo!(
            "send a ping request for node {} to the node on {} and time the pong",
            node.fmt_short(),
            self.socket_path.display(),
        )
    }
}
