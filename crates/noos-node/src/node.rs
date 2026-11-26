//! The daemon side of a node.

use iroh::Endpoint;

use crate::{Config, NodeId, Result};

/// A running node: its iroh endpoint plus the local socket the CLI talks to.
///
/// # How it works
///
/// [`spawn`](Self::spawn) does three things:
/// 1. loads the node's state from [`Config::data_dir`], creating it on first run;
/// 2. binds an iroh [`Endpoint`] so other nodes can dial this node by its ID;
/// 3. serves [`Config::socket_path`], answering [`Client`](crate::Client) requests.
///
/// After that the node keeps running on its own; the `Node` value is only a
/// handle on it.
///
/// # Membership, not connections
///
/// Incoming connections are accepted only from members of this node's network, and
/// outgoing ones are dialled to a member when a request needs one: a ping, a join, an
/// announcement, or a member-list sync. The node holds no link to a member it is not
/// currently talking to.
///
/// Two members meeting exchange their member lists for the network ID they share and
/// merge them, which is how a member that was offline during a join learns about it.
///
/// # Lifetime
///
/// Call [`shutdown`](Self::shutdown) to stop the node cleanly. Dropping the handle
/// without shutting down leaves the node running until the runtime exits.
///
/// [`Endpoint`]: iroh::Endpoint
#[derive(Debug)]
pub struct Node {
    endpoint: Endpoint,
    // TODO: the network store (network ID, members, removal markers) and the local
    // socket server task.
}

impl Node {
    /// Start a node with `config`.
    ///
    /// On first use this creates `config.data_dir` and writes the node's ed25519
    /// secret key to [`Config::secret_key_path`] with mode `0600`. The key is never
    /// printed or logged, so a node keeps the same [`NodeId`] across restarts.
    ///
    /// Fails if the state cannot be read or written ([`crate::Error::Io`]) or if the
    /// endpoint cannot be bound.
    ///
    /// [`crate::Error::Io`]: crate::Error::Io
    #[allow(clippy::unused_async)]
    pub async fn spawn(config: Config) -> Result<Node> {
        todo!(
            "load or create {} (mode 0600), bind the iroh endpoint for {:?} with the \
             noos ALPN, load or create {} (network ID, members with generations and \
             removal markers), and serve {} for Client requests",
            config.secret_key_path().display(),
            config.network,
            config.net_path().display(),
            config.socket_path.display(),
        )
    }

    /// This node's ID, which other nodes dial.
    pub fn id(&self) -> NodeId {
        NodeId::from(self.endpoint.id())
    }

    /// Stop the node: stop accepting local requests, close its iroh connections,
    /// then close the endpoint.
    ///
    /// Returns once the node has stopped. The state on disk is left in place, so a
    /// later [`spawn`](Self::spawn) with the same [`Config`] keeps the same ID and
    /// the same network.
    #[allow(clippy::unused_async)]
    pub async fn shutdown(self) -> Result<()> {
        todo!(
            "stop the local socket server, close the endpoint {}",
            self.id()
        )
    }
}
