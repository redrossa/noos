//! The CLI side: requests to the local node over its Unix socket.

use std::{
    io,
    path::{Path, PathBuf},
};

use iroh::EndpointId;
use tokio::{
    net::UnixStream,
    time::{Duration, timeout},
};

use crate::{
    Config, Error, Invite, Network, NodeId, Pong, Result,
    protocol::{self, Reply, Request},
};

/// How long a request may take before it is given up on.
///
/// The socket is on this machine, so this only fires for a node that is wedged: it is
/// there so a command cannot hang forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// A client for the local node.
///
/// Every `noos` command is one method here: the CLI parses arguments, calls a method,
/// and prints the result. Each method sends a framed request to the node on
/// [`Config::socket_path`] and waits for its reply, so the CLI never holds a connection
/// to a remote node and needs no keys of its own.
///
/// [`Client::connect`] is what proves a node is there: it sends a `Hello` and keeps
/// the node ID the answer carries, so a socket file with nothing behind it is
/// reported rather than trusted. It fails with [`crate::Error::NodeNotRunning`] when
/// the socket is missing or nothing answers it, which is how the CLI reports "no node
/// is running". Requests that take too long fail with [`crate::Error::Timeout`] and
/// leave that connection unusable: connect again.
///
/// [`crate::Error::NodeNotRunning`]: crate::Error::NodeNotRunning
/// [`crate::Error::Timeout`]: crate::Error::Timeout
#[derive(Debug)]
pub struct Client {
    /// The local node socket this client talks to.
    socket_path: PathBuf,
    /// The connection [`connect`](Self::connect) opened, reused by every request.
    stream: UnixStream,
    /// The node this client is talking to, from its `Hello` answer.
    node: NodeId,
}

impl Client {
    /// Connect to the node configured by `config`.
    ///
    /// Fails with [`crate::Error::NodeNotRunning`] when the socket does not exist
    /// or nothing is listening on it, including a socket file a killed node left
    /// behind.
    ///
    /// [`crate::Error::NodeNotRunning`]: crate::Error::NodeNotRunning
    pub async fn connect(config: &Config) -> Result<Client> {
        let socket = &config.socket_path;
        let mut stream = UnixStream::connect(socket).await.map_err(|err| {
            // No file, or a file with no node listening on it.
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) {
                return Error::NodeNotRunning {
                    socket: socket.clone(),
                };
            }
            Error::Io(err)
        })?;

        let node = match request(&mut stream, socket, Request::Hello).await? {
            Reply::Hello { node, protocol } => {
                // TODO: report a protocol mismatch once there is something useful to
                // say about one, e.g. "this node speaks protocol v1, update noos".
                let _ = protocol;
                EndpointId::from_bytes(&node)
                    .map(NodeId::from)
                    .map_err(invalid_answer)?
            }
            reply => {
                return Err(invalid_answer_str(format!(
                    "the node answered Hello with {reply:?}"
                )));
            }
        };

        Ok(Client {
            socket_path: socket.clone(),
            stream,
            node,
        })
    }

    /// The node this client talks to.
    ///
    /// This is the ID every other node dials to reach it.
    pub fn node_id(&self) -> NodeId {
        self.node
    }

    /// Ask this node to stop itself (`noos daemon` then exits).
    ///
    /// The node answers before it stops, so this returning `Ok` means the request
    /// reached it, not that it has finished stopping: the state on disk is left in
    /// place and a later node in the same [`Config`] keeps the same [`NodeId`].
    pub async fn shutdown(&mut self) -> Result<()> {
        request(&mut self.stream, &self.socket_path, Request::Shutdown).await?;
        Ok(())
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
            "send an invite request to node {} on {} and return the ticket it issues",
            self.node.fmt_short(),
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
            "send a leave request to node {}: announce the departure to every reachable \
             member, then forget the network and its members",
            self.node.fmt_short(),
        )
    }

    /// Ask the local node for its network (`noos net`).
    ///
    /// [`Network::network`](crate::Network::network) is `None` when this node is in
    /// no network. [`Network::members`](crate::Network::members) lists every other
    /// member of it, each with its current link state: a member listed with
    /// `connection: None` is trusted but not connected right now.
    #[allow(clippy::unused_async)]
    pub async fn network(&mut self) -> Result<Network> {
        todo!(
            "send a network request to node {} and return its network ID, its members, and \
             the route of any link open to each right now",
            self.node.fmt_short(),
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
            "send a ping request for node {} to node {} and time the pong",
            node.fmt_short(),
            self.node.fmt_short(),
        )
    }
}

/// One request and its answer, on a connection to a local node.
async fn request(stream: &mut UnixStream, socket: &Path, request: Request) -> Result<Reply> {
    let answered = timeout(REQUEST_TIMEOUT, async {
        protocol::send(stream, &request).await?;
        protocol::recv(stream).await
    })
    .await
    .map_err(|_elapsed| Error::Timeout {
        after: REQUEST_TIMEOUT,
    })??;

    answered.ok_or_else(|| Error::NodeNotRunning {
        socket: socket.to_owned(),
    })
}

/// A node answered with something this client cannot use.
fn invalid_answer(err: iroh::KeyParsingError) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, err))
}

/// The same, for a reply of the wrong shape.
fn invalid_answer_str(message: String) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, message))
}
