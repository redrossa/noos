//! The CLI side: requests to the local node over its local socket.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};

use crate::{
    Config, Dns, DnsService, Error, Exposed, Invite, Member, MemberHardware, NamedNode, Network,
    NetworkId, NetworkName, NodeId, NodeName, Pong, Resources, Result, RunInput, RunOutput,
    Service, SocketName, TcpAddress, Usage, absolute_path, frame,
    local::{self, ClientStream},
    probe::PROBE_LIMIT,
    protocol::{self, Failure, Reply, Request},
    sockets::address_from_text,
};
use iroh::EndpointId;
use std::net::Ipv4Addr;
use tokio::{
    io::{ReadHalf, WriteHalf},
    time::{Duration, timeout},
};

/// How long a request to the local node may take before it is given up on.
///
/// The socket is on this machine and every request this covers is answered from the node's
/// own state, so this only fires for a node that is wedged: it is there so a command cannot
/// hang forever.
///
/// Three requests do not get this, because they make the node dial other nodes:
/// [`Client::join`], [`Client::ping`] and [`Client::leave`], which get
/// [`JOIN_REQUEST_TIMEOUT`], [`PING_REQUEST_TIMEOUT`] and [`LEAVE_REQUEST_TIMEOUT`].
///
/// [`Client::join`]: Client::join
/// [`Client::ping`]: Client::ping
/// [`Client::leave`]: Client::leave
/// [`LEAVE_REQUEST_TIMEOUT`]: crate::LEAVE_REQUEST_TIMEOUT
/// [`JOIN_REQUEST_TIMEOUT`]: crate::JOIN_REQUEST_TIMEOUT
/// [`PING_REQUEST_TIMEOUT`]: crate::PING_REQUEST_TIMEOUT
pub const LOCAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a [`Client::join`] request is allowed for.
///
/// A join is the one request that makes the node dial another node, which may be on the far
/// side of a relay, so it is given far longer than a request answered from memory. Not
/// forever: a join against a node that will never answer has to end, and the code it was
/// spent on is gone either way.
///
/// It is 5 seconds more than the node's own allowance for a join
/// ([`DEFAULT_JOIN_LIMIT`]), which is what makes the *node* the one that gives up first: a
/// join that fails is reported as the failure the node saw — no connection, or no answer —
/// rather than as this client stopping listening while its own node was still dialling.
///
/// [`DEFAULT_JOIN_LIMIT`]: crate::DEFAULT_JOIN_LIMIT
pub const JOIN_REQUEST_TIMEOUT: Duration = Duration::from_secs(35);

/// How long a [`Client::ping`] request is allowed for.
///
/// A ping is the other request that makes the node dial another node, and it gets far less than
/// a join does: one question, to one member this node already trusts, with no code to redeem and
/// no network to tell about. Still more than iroh is willing to keep dialling, and still more
/// than the node's own allowance ([`DEFAULT_PING_LIMIT`]), so the node gives up first and the
/// failure a person reads is the node's — a member that was not there, or a member that answered
/// nothing — rather than this client stopping listening while the ping it asked for was still
/// going.
///
/// [`DEFAULT_PING_LIMIT`]: crate::DEFAULT_PING_LIMIT
pub const PING_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a [`Client::leave`] request is allowed for.
///
/// Leaving makes the node tell every member it can reach, in parallel, each within
/// [`Config::announce_timeout`]: this is the default of that ([`DEFAULT_ANNOUNCE_TIMEOUT`])
/// and 5 seconds more, so the node is done telling before this client stops listening.
///
/// [`Config::announce_timeout`]: crate::Config::announce_timeout
/// [`DEFAULT_ANNOUNCE_TIMEOUT`]: crate::DEFAULT_ANNOUNCE_TIMEOUT
pub const LEAVE_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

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
    stream: ClientStream,
    /// The node this client is talking to, from its `Hello` answer.
    node: NodeId,
    /// The protocol version that node speaks, from the same answer.
    protocol: u32,
    /// Where a run in a copy of a folder keeps its changes aside: [`Config::runs_path`].
    runs: PathBuf,
}

impl Client {
    /// Connect to the node configured by `config`.
    ///
    /// Fails with [`crate::Error::NodeNotRunning`] when the socket does not exist
    /// or nothing is listening on it, including a socket file a killed node left
    /// behind and any other kind of file at that path.
    ///
    /// [`crate::Error::NodeNotRunning`]: crate::Error::NodeNotRunning
    pub async fn connect(config: &Config) -> Result<Client> {
        let socket = &config.socket_path;
        let mut stream = local::connect(socket).await?;

        let (node, protocol) = match request(&mut stream, socket, Request::Hello).await? {
            Reply::Hello { node, protocol } => {
                let node = EndpointId::from_bytes(&node)
                    .map(NodeId::from)
                    .map_err(invalid_answer)?;
                (node, protocol)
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
            protocol,
            runs: config.runs_path(),
        })
    }

    /// The node this client talks to.
    ///
    /// This is the ID every other node dials to reach it.
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        self.node
    }

    /// Ask this node to stop itself (`noos stop`).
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
    /// Any member may invite, not only the node that formed the network. A node in no
    /// network may invite too: if the invite is accepted, that is how the network forms.
    ///
    /// The node holds one invite at a time, so asking again replaces the code it issued
    /// before, which stops working immediately. A code lasts [`Config::invite_ttl`],
    /// enrolls exactly one node, and lives only in the node's memory, so restarting the
    /// node invalidates it. Nothing about it outlives the node until `join` redeems it.
    ///
    /// [`Config::invite_ttl`]: crate::Config::invite_ttl
    pub async fn invite(&mut self) -> Result<Invite> {
        let ticket = match request(&mut self.stream, &self.socket_path, Request::Invite).await? {
            Reply::Invite { ticket } => ticket,
            reply => {
                return Err(invalid_answer_str(format!(
                    "the node answered Invite with {reply:?}"
                )));
            }
        };

        ticket.parse()
    }

    /// Ask the local node to join the network of the invite's node (`noos join`).
    ///
    /// The local node dials the inviter on the invite's address, presents the secret, its
    /// own address and its counter, and on acceptance has the network and the inviter's
    /// record merged into its own before this returns — the inviter among them, which is the member this
    /// node can certainly dial today. A node that reports a network has the file that says
    /// so.
    ///
    /// The inviter answers only after it has told its own members about this node, or given
    /// up on each of them, so a member named in the answer already holds this node's address
    /// and can be dialled without going through the inviter. That is also what makes a join
    /// take a little while on a network with a member that is offline: up to the inviter's
    /// [`Config::announce_timeout`], once, because it tells them in parallel.
    ///
    /// [`Config::announce_timeout`]: crate::Config::announce_timeout
    ///
    /// Fails with [`crate::Error::AlreadyInNetwork`] if this node is already in a network,
    /// which it reports before contacting the inviter, with [`crate::Error::Rejected`] if
    /// the inviter does not accept the secret — a code that was wrong, already used,
    /// replaced by a newer invite, or too old, in the same words either way — and with
    /// [`crate::Error::Unreachable`] if whoever answers that address is not the node the
    /// invite names.
    ///
    /// Two refusals are local, so nobody is dialled and the code is untouched: joining while
    /// already in a network, and joining an invite this node itself issued.
    ///
    /// A join that reaches nobody ends as [`crate::Error::Unreachable`]: the node gives up on
    /// the dial when its own [`Config::join_limit`] runs out, because iroh otherwise keeps
    /// dialling an address far longer than anyone should wait. Reaching the inviter and
    /// getting no answer ends as [`crate::Error::Timeout`], reporting the limit the node
    /// waited out. Both are the node giving up on the join rather than a command that stopped
    /// listening, so this node records nothing in either case.
    ///
    /// The inviter is a different matter: a join that ran out *after* its offer was presented
    /// may have been accepted and recorded there, because its answer is what went missing.
    /// That is recoverable — a new code joins the same network, and a member a record already
    /// holds is not listed twice.
    ///
    /// This client allows a join [`JOIN_REQUEST_TIMEOUT`], 5 seconds more than the node's own
    /// allowance, so the failure a person reads names the thing that gave up. The one case
    /// where this client answers first is a node that is wedged; then the join it was asked
    /// for may still have happened, and `noos net` reports what the node stored.
    ///
    /// [`Config::join_limit`]: crate::Config::join_limit
    /// [`JOIN_REQUEST_TIMEOUT`]: crate::JOIN_REQUEST_TIMEOUT
    /// [`crate::Error::AlreadyInNetwork`]: crate::Error::AlreadyInNetwork
    /// [`crate::Error::Rejected`]: crate::Error::Rejected
    /// [`crate::Error::Unreachable`]: crate::Error::Unreachable
    /// [`crate::Error::Timeout`]: crate::Error::Timeout
    pub async fn join(&mut self, invite: &Invite) -> Result<()> {
        let request = Request::Join {
            secret: *invite.secret(),
            inviter: invite.endpoint_addr().clone(),
        };

        match request_within(
            &mut self.stream,
            &self.socket_path,
            request,
            JOIN_REQUEST_TIMEOUT,
        )
        .await?
        {
            Reply::Joined => Ok(()),
            // A timeout here is the node's own limit, which is shorter than this client's
            // allowance for a join, so it is what a join that ran out reports: the node
            // reached the inviter and got no answer.
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Join with {reply:?}"
            ))),
        }
    }

    /// Stop this node's membership in its network (`noos leave`).
    ///
    /// The node stamps its leave with the next value of its counter, tells every member it
    /// can reach in parallel (each within [`Config::announce_timeout`]), then forgets the
    /// network: its network ID and member list are gone from its state. It keeps its
    /// counter, so a later join is stamped above this leave, and its secret key, so its
    /// [`NodeId`](crate::NodeId) is unchanged and any member can invite it again. The
    /// invite it held, if any, is retired: it was for the network this node is leaving.
    ///
    /// Telling the members is best effort, so leaving succeeds even when none of them is
    /// reachable. A member that missed it still lists this node until it learns the leave:
    /// from a member that heard it, when the two sync, or from this node itself, which
    /// answers that member's next dial with "not in your network".
    ///
    /// Fails with [`crate::Error::NotInNetwork`], changing nothing, if this node is in no
    /// network.
    ///
    /// This client allows a leave [`LEAVE_REQUEST_TIMEOUT`], 5 seconds more than the
    /// default announcement limit.
    ///
    /// [`Config::announce_timeout`]: crate::Config::announce_timeout
    /// [`LEAVE_REQUEST_TIMEOUT`]: crate::LEAVE_REQUEST_TIMEOUT
    /// [`crate::Error::NotInNetwork`]: crate::Error::NotInNetwork
    pub async fn leave(&mut self) -> Result<()> {
        match request_within(
            &mut self.stream,
            &self.socket_path,
            Request::Leave,
            LEAVE_REQUEST_TIMEOUT,
        )
        .await?
        {
            Reply::Left => Ok(()),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Leave with {reply:?}"
            ))),
        }
    }

    /// Remove `node` from this node's network (`noos remove`), for good.
    ///
    /// The node stops taking `node` as a member before it answers: it no longer lists it, nor
    /// its hardware, and refuses it as it refuses a node that was never a member, including
    /// its join. It tells the other members afterwards, and they learn of it from any member
    /// that knows of it. `node` itself isn't told.
    ///
    /// Fails, changing nothing, with [`Error::NotInNetwork`] when this node is in no network,
    /// [`Error::RemoveSelf`] when `node` is this node, and [`Error::NotMember`] when this node
    /// doesn't list `node`, in that order. A node on an older noos answers
    /// [`Error::NodeOutdated`].
    pub async fn remove(&mut self, node: NodeId) -> Result<()> {
        if self.protocol < REMOVE_PROTOCOL {
            return Err(Error::NodeOutdated {
                protocol: self.protocol,
            });
        }

        let asked = Request::Remove {
            node: *EndpointId::from(node).as_bytes(),
        };
        match request(&mut self.stream, &self.socket_path, asked).await? {
            Reply::Removed => Ok(()),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Remove with {reply:?}"
            ))),
        }
    }

    /// Ask the local node for its network (`noos net`).
    ///
    /// [`Network::network`](crate::Network::network) is `None` when this node is in no network.
    /// [`Network::members`](crate::Network::members) lists every other member of it, each with what
    /// this node currently holds to it.
    ///
    /// This is answered from what the local node has, without asking anyone else and without
    /// dialling anybody: a member that is offline is still listed, because membership is stored
    /// rather than observed. A member's `connection` is the other half, and a route is only
    /// something a live connection can say: `Some(route)` for a member this node holds a connection
    /// to, and `None` for one it does not — nobody has dialled it since this node started, or the
    /// connection that last reached it has ended, because it went unused for
    /// [`Config::idle_limit`] or failed to answer something.
    ///
    /// [`Client::ping`]: Client::ping
    /// [`Config::idle_limit`]: crate::Config::idle_limit
    pub async fn network(&mut self) -> Result<Network> {
        let (network, members) =
            match request(&mut self.stream, &self.socket_path, Request::Network).await? {
                Reply::Network { network, members } => (network, members),
                reply => {
                    return Err(invalid_answer_str(format!(
                        "the node answered Network with {reply:?}"
                    )));
                }
            };

        let members = members
            .iter()
            .map(|member| {
                let id = EndpointId::from_bytes(&member.node).map_err(invalid_answer)?;

                Ok(Member {
                    node: NodeId::from(id),
                    connection: member.route,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Network {
            network: network.map(NetworkId::from_bytes),
            members,
        })
    }

    /// Ask the local node for the hardware of every node in its network (`noos resources`).
    ///
    /// Answered from what the node has, without dialling anybody: its own hardware, read when
    /// it started, and for each member the hardware that member last gave it, or `None` for a
    /// member that has given none since it last joined. With each, the usage the node last
    /// measured, or the member last gave it in the last 30 seconds; unknown otherwise, and on a
    /// node from before usage was measured.
    ///
    /// Fails with [`crate::Error::NodeOutdated`] for a node that runs a version of noos
    /// from before this request, which could not read it.
    ///
    /// [`crate::Error::NodeOutdated`]: crate::Error::NodeOutdated
    pub async fn resources(&mut self) -> Result<Resources> {
        if self.protocol < RESOURCES_PROTOCOL {
            return Err(Error::NodeOutdated {
                protocol: self.protocol,
            });
        }

        // A node that just started may still be reading its machine, and answers once done.
        let (hardware, members) = match request_within(
            &mut self.stream,
            &self.socket_path,
            Request::Resources,
            RESOURCES_REQUEST_TIMEOUT,
        )
        .await?
        {
            Reply::Resources { hardware, members } => (hardware, members),
            reply => {
                return Err(invalid_answer_str(format!(
                    "the node answered Resources with {reply:?}"
                )));
            }
        };

        // A node from before usage was measured knows none, which is what an unknown one is.
        let (usage, mut usages) = if self.protocol < USAGE_PROTOCOL {
            (Usage::default(), HashMap::new())
        } else {
            self.usage().await?
        };

        let members = members
            .into_iter()
            .map(|member| {
                let node =
                    NodeId::from(EndpointId::from_bytes(&member.node).map_err(invalid_answer)?);

                Ok(MemberHardware {
                    node,
                    hardware: member.hardware,
                    usage: usages.remove(&node).unwrap_or_default(),
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Resources {
            hardware,
            usage,
            members,
        })
    }

    /// Ask the local node for its usage and each member's, by node ID.
    async fn usage(&mut self) -> Result<(Usage, HashMap<NodeId, Usage>)> {
        let (usage, members) =
            match request(&mut self.stream, &self.socket_path, Request::Usage).await? {
                Reply::Usage { usage, members } => (usage, members),
                reply => {
                    return Err(invalid_answer_str(format!(
                        "the node answered Usage with {reply:?}"
                    )));
                }
            };

        let members = members
            .into_iter()
            .map(|member| {
                let id = EndpointId::from_bytes(&member.node).map_err(invalid_answer)?;
                Ok((NodeId::from(id), member.usage))
            })
            .collect::<Result<_>>()?;

        Ok((usage, members))
    }

    /// Ask the local node to ping another node (`noos ping`).
    ///
    /// The local node dials that member on the member protocol and asks it whether it is there.
    /// What comes back is what that dial saw, which is nothing this node's own state could have
    /// said: the round-trip time, measured by the node on its connection to the member — sending
    /// the ping to receiving the answer, including the other node's handling time, and nothing of
    /// the socket hop between this node and this client — and the [`Route`] the answer travelled
    /// on.
    ///
    /// A member is dialled from this node's record, which is what makes a network a network: a
    /// member this node was merely *told* about can be pinged, on the address whoever told it
    /// about that member had.
    ///
    /// The refusals name who said no:
    ///
    /// - [`crate::Error::NotMember`] for a node this node does not list, which it refuses before
    ///   dialling anything — its own ID among them, since a node is not a member of its own
    ///   network.
    /// - [`crate::Error::Rejected`] for a member that was reached and closed the connection
    ///   because it does not list *this* node, which is a member list disagreeing at one end.
    /// - [`crate::Error::Unreachable`] for a member that is not there, or is no longer on the
    ///   address this node has for it.
    /// - [`crate::Error::Timeout`] for a member that took the connection and answered nothing on
    ///   it, carrying this node's own [`Config::ping_limit`].
    ///
    /// A ping is also what makes a member reportable as connected. The connection it travelled on is
    /// held afterwards — reused by the next ping or announcement to that member, and reported by
    /// [`Client::network`] — and a ping that got no answer takes it back out, so what `noos net`
    /// reports is a connection this node has, not one it once had.
    ///
    /// This client allows a ping [`PING_REQUEST_TIMEOUT`], 5 seconds more than the node allows
    /// itself, so a ping that fails is reported as the node giving up on it.
    ///
    /// [`Config::ping_limit`]: crate::Config::ping_limit
    /// [`PING_REQUEST_TIMEOUT`]: crate::PING_REQUEST_TIMEOUT
    /// [`Route`]: crate::Route
    /// [`crate::Error::NotMember`]: crate::Error::NotMember
    /// [`crate::Error::Rejected`]: crate::Error::Rejected
    /// [`crate::Error::Timeout`]: crate::Error::Timeout
    /// [`crate::Error::Unreachable`]: crate::Error::Unreachable
    ///
    /// A node on local protocol 10 or earlier can't say whether the connection is post-quantum,
    /// so its pong says it isn't.
    pub async fn ping(&mut self, node: NodeId) -> Result<Pong> {
        let node = *EndpointId::from(node).as_bytes();
        let request = if self.protocol < KEY_EXCHANGE_PROTOCOL {
            Request::Ping { node }
        } else {
            Request::PingWithKeyExchange { node }
        };

        match request_within(
            &mut self.stream,
            &self.socket_path,
            request,
            PING_REQUEST_TIMEOUT,
        )
        .await?
        {
            Reply::Pong { rtt, route } => Ok(Pong {
                rtt,
                route,
                post_quantum: false,
            }),
            Reply::PongWithKeyExchange {
                rtt,
                route,
                post_quantum,
            } => Ok(Pong {
                rtt,
                route,
                post_quantum,
            }),
            // A timeout here is the node's own allowance for a ping, which is shorter than this
            // client's, so it is what a ping that ran out reports: a member that was reached,
            // and answered nothing.
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Ping with {reply:?}"
            ))),
        }
    }
}

impl Client {
    /// Offer the Unix socket at `path` to the members of this node's network as `name`
    /// (`noos expose`), replacing the path `name` had.
    ///
    /// `path` is made absolute, without `.` or `..` parts, relative to this process's
    /// directory. It need not exist yet. Fails with [`Error::InsideDataDir`], changing
    /// nothing, for a path inside the node's data folder, judged without following symbolic
    /// links. A node on an older noos answers [`Error::NodeOutdated`].
    pub async fn expose(&mut self, name: &SocketName, path: &Path) -> Result<()> {
        self.speaks(SOCKETS_PROTOCOL)?;

        let path = absolute_path(path)?;
        let path = path.to_str().ok_or_else(|| {
            Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not valid UTF-8", path.display()),
            ))
        })?;
        let asked = Request::Expose {
            name: name.to_string(),
            path: path.to_owned(),
        };

        match request(&mut self.stream, &self.socket_path, asked).await? {
            Reply::Exposed => Ok(()),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Expose with {reply:?}"
            ))),
        }
    }

    /// Offer the TCP address `address` to the members of this node's network as `name`
    /// (`noos expose`), replacing what `name` had. Nothing need listen there yet.
    ///
    /// A node on an older noos answers [`Error::NodeOutdated`].
    pub async fn expose_tcp(&mut self, name: &SocketName, address: &TcpAddress) -> Result<()> {
        self.speaks(TCP_PROTOCOL)?;

        let asked = Request::ExposeTcp {
            name: name.to_string(),
            address: address.to_string(),
        };
        match request(&mut self.stream, &self.socket_path, asked).await? {
            Reply::Exposed => Ok(()),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered ExposeTcp with {reply:?}"
            ))),
        }
    }

    /// Stop offering `name` (`noos unexpose`). Connections already open through it stay open.
    ///
    /// Fails with [`Error::NotExposed`] when this node doesn't expose `name`.
    pub async fn unexpose(&mut self, name: &SocketName) -> Result<()> {
        self.speaks(SOCKETS_PROTOCOL)?;

        let asked = Request::Unexpose {
            name: name.to_string(),
        };
        match request(&mut self.stream, &self.socket_path, asked).await? {
            Reply::Unexposed => Ok(()),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Unexpose with {reply:?}"
            ))),
        }
    }

    /// The sockets this node offers (`noos exposed`), ordered by name.
    pub async fn exposed(&mut self) -> Result<Vec<Exposed>> {
        self.speaks(SOCKETS_PROTOCOL)?;

        let sockets = match request(&mut self.stream, &self.socket_path, Request::Exposed).await? {
            Reply::Sockets { sockets } => sockets,
            reply => {
                return Err(invalid_answer_str(format!(
                    "the node answered Exposed with {reply:?}"
                )));
            }
        };

        sockets
            .into_iter()
            .map(|socket| {
                let name = socket.name.parse().map_err(|err: Error| {
                    invalid_answer_str(format!("the node reported a bad name: {err}"))
                })?;
                let address = address_from_text(&socket.path).map_err(|err| {
                    invalid_answer_str(format!("the node reported a bad address: {err}"))
                })?;
                Ok(Exposed { name, address })
            })
            .collect()
    }

    /// Join this connection to a new connection to the socket `node` exposes as `name`
    /// (`noos forward`), and return it: bytes written to it arrive at that socket, and
    /// bytes that socket writes can be read from it.
    ///
    /// `node` may be this node, in a network or not. Fails with [`Error::NotMember`] for a
    /// node this node doesn't list, or one that doesn't list this node;
    /// [`Error::Unreachable`] for a member that can't be reached; [`Error::DoesNotExpose`]
    /// for a name it doesn't expose, including a member on noos 0.1.12 or earlier; and
    /// [`Error::CouldNotConnect`] when nothing accepts connections at its path, or the path
    /// leads into its data folder.
    ///
    /// The node allows itself its [`Config::ping_limit`] to reach the member and be answered,
    /// and this client allows it [`PING_REQUEST_TIMEOUT`], so it is the node that gives up and
    /// says why.
    ///
    /// [`Config::ping_limit`]: crate::Config::ping_limit
    pub async fn forward(mut self, node: NodeId, name: &SocketName) -> Result<ClientStream> {
        self.speaks(SOCKETS_PROTOCOL)?;

        let asked = Request::Forward {
            node: *EndpointId::from(node).as_bytes(),
            name: name.to_string(),
        };
        match request_within(
            &mut self.stream,
            &self.socket_path,
            asked,
            PING_REQUEST_TIMEOUT,
        )
        .await?
        {
            Reply::Forwarding => Ok(self.stream),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Forward with {reply:?}"
            ))),
        }
    }

    /// Join this connection to a new connection to the socket `node` exposes as `name`, and
    /// return the two halves of the join (`noos connect`): one to send the socket its standard
    /// input, one to read what it sends.
    ///
    /// `node` may be this node, in a network or not. It fails as [`Client::forward`] does, for
    /// the same cases and with the same errors.
    pub async fn proxy(
        mut self,
        node: NodeId,
        name: &SocketName,
    ) -> Result<(ConnectInput, ConnectOutput)> {
        self.speaks(CONNECT_PROTOCOL)?;

        let asked = Request::Connect {
            node: *EndpointId::from(node).as_bytes(),
            name: name.to_string(),
        };
        match request_within(
            &mut self.stream,
            &self.socket_path,
            asked,
            PING_REQUEST_TIMEOUT,
        )
        .await?
        {
            Reply::Forwarding => {
                let (reader, writer) = tokio::io::split(self.stream);
                Ok((ConnectInput { writer }, ConnectOutput { reader }))
            }
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Forwarding with {reply:?}"
            ))),
        }
    }

    /// Run `command`, the program and its arguments as bytes, on the member `node` (`noos run`),
    /// and return the two halves of the run: one to send the command its standard input, one to
    /// read what it does.
    ///
    /// Fails with [`Error::NotInNetwork`] in no network, [`Error::NotMember`] for a node this node
    /// doesn't list, [`Error::Unreachable`] for a member that can't be reached,
    /// [`Error::DoesNotAcceptRuns`] for a member that doesn't let this node run commands on it, and
    /// [`Error::CouldNotStart`] when the member couldn't start the command.
    ///
    /// Dropping both halves stops the command. The node allows itself its [`Config::ping_limit`]
    /// to reach the member and have the command started, and this client allows it
    /// [`PING_REQUEST_TIMEOUT`], so it is the node that gives up and says why. A node on an older
    /// noos answers [`Error::NodeOutdated`].
    ///
    /// [`Config::ping_limit`]: crate::Config::ping_limit
    pub async fn run(
        mut self,
        node: NodeId,
        command: Vec<Vec<u8>>,
    ) -> Result<(RunInput, RunOutput)> {
        self.speaks(RUNS_PROTOCOL)?;

        let asked = Request::Run {
            node: *EndpointId::from(node).as_bytes(),
            command,
        };
        match request_within(
            &mut self.stream,
            &self.socket_path,
            asked,
            PING_REQUEST_TIMEOUT,
        )
        .await?
        {
            Reply::Running => Ok(crate::run::halves(self.stream, None)),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Run with {reply:?}"
            ))),
        }
    }

    /// [`Client::run`], in a copy of the folder at `folder`, absolute, rather than the home folder
    /// of the member's user (`noos run --here`): every file, folder and link in it but what its
    /// `.noosignore` matches. The changes the command makes there are brought back into `folder`
    /// before [`RunEvent::Exited`](crate::RunEvent::Exited), with a
    /// [`RunEvent::Kept`](crate::RunEvent::Kept) for each path changed in `folder` too while it
    /// ran. [`RunInput::stopper`] stops the command and still brings them back.
    ///
    /// Fails as [`Client::run`] does, and with [`Error::CouldNotCopy`], before anything starts,
    /// for a path in `folder` that can't be read, or a folder in it that can't be written to. A
    /// node on an older noos answers [`Error::NodeOutdated`].
    pub async fn run_here(
        mut self,
        node: NodeId,
        command: Vec<Vec<u8>>,
        folder: &Path,
    ) -> Result<(RunInput, RunOutput)> {
        self.speaks(HERE_PROTOCOL)?;
        let snapshot = crate::folder::scan(folder).map_err(|path| Error::CouldNotCopy { path })?;

        let asked = Request::RunHere {
            node: *EndpointId::from(node).as_bytes(),
            command,
            ignore: snapshot.ignore_text().to_vec(),
        };
        match request_within(
            &mut self.stream,
            &self.socket_path,
            asked,
            PING_REQUEST_TIMEOUT,
        )
        .await?
        {
            Reply::SendCopy => (),
            Reply::Failed(failure) => return Err(failure_error(failure)?),
            reply => {
                return Err(invalid_answer_str(format!(
                    "the node answered RunHere with {reply:?}"
                )));
            }
        }

        let mut reader = snapshot.reader();
        while let Some(item) = reader
            .next_item()
            .map_err(|path| Error::CouldNotCopy { path })?
        {
            frame::send(&mut self.stream, &crate::protocol::RunInput::Item(item)).await?;
        }

        // As long as the copy takes the member to write and the command to start.
        let reply = frame::recv(&mut self.stream)
            .await?
            .ok_or_else(|| Error::NodeNotRunning {
                socket: self.socket_path.clone(),
            })?;
        match reply {
            Reply::RunningHere { run } => {
                let here = crate::run::Here::new(
                    folder.to_path_buf(),
                    snapshot.ignore_text(),
                    reader.into_manifest(),
                    crate::runs_log::RunId::from_bytes(run),
                    self.runs.clone(),
                );
                Ok(crate::run::halves(self.stream, Some(here)))
            }
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered RunHere with {reply:?}"
            ))),
        }
    }

    /// The members this node lets run commands on it (`noos accept-runs`), ordered as their IDs
    /// are written.
    ///
    /// A node on an older noos answers [`Error::NodeOutdated`].
    pub async fn accept_runs(&mut self) -> Result<Vec<NodeId>> {
        self.speaks(RUNS_PROTOCOL)?;

        let nodes = match request(&mut self.stream, &self.socket_path, Request::AcceptRuns).await? {
            Reply::AcceptedRuns { nodes } => nodes,
            reply => {
                return Err(invalid_answer_str(format!(
                    "the node answered AcceptRuns with {reply:?}"
                )));
            }
        };

        nodes
            .iter()
            .map(|node| node_id(node, "AcceptedRuns"))
            .collect()
    }

    /// Let the member `node` run commands on this node (`noos accept-runs add`), as it may have
    /// already. Fails with [`Error::NotMember`], changing nothing, for a node that isn't a member
    /// of this node's network: in no network, none is.
    ///
    /// A node on an older noos answers [`Error::NodeOutdated`].
    pub async fn accept_runs_add(&mut self, node: NodeId) -> Result<()> {
        self.speaks(RUNS_PROTOCOL)?;

        let asked = Request::AcceptRunsAdd {
            node: *EndpointId::from(node).as_bytes(),
        };
        match request(&mut self.stream, &self.socket_path, asked).await? {
            Reply::AcceptRunsChanged => Ok(()),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered AcceptRunsAdd with {reply:?}"
            ))),
        }
    }

    /// Stop letting `node` run commands on this node (`noos accept-runs remove`). Fails with
    /// [`Error::NotAllowedToRun`], changing nothing, for a node that isn't allowed to.
    ///
    /// A node on an older noos answers [`Error::NodeOutdated`].
    pub async fn accept_runs_remove(&mut self, node: NodeId) -> Result<()> {
        self.speaks(RUNS_PROTOCOL)?;

        let asked = Request::AcceptRunsRemove {
            node: *EndpointId::from(node).as_bytes(),
        };
        match request(&mut self.stream, &self.socket_path, asked).await? {
            Reply::AcceptRunsChanged => Ok(()),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered AcceptRunsRemove with {reply:?}"
            ))),
        }
    }

    /// The names exposed anywhere in this node's network (`noos services`), ordered by name, each
    /// with its port, if it has one, and the nodes that expose it, ordered by node ID: this
    /// node's own, and those each member last gave it.
    ///
    /// Answered from what the node has, without dialling anybody. A node on an older noos answers
    /// [`Error::NodeOutdated`].
    pub async fn services(&mut self) -> Result<Vec<Service>> {
        self.speaks(SERVICES_PROTOCOL)?;

        let services = match request(&mut self.stream, &self.socket_path, Request::Services).await?
        {
            Reply::Services { services } => services,
            reply => {
                return Err(invalid_answer_str(format!(
                    "the node answered Services with {reply:?}"
                )));
            }
        };

        services
            .into_iter()
            .map(|service| {
                let nodes = service
                    .nodes
                    .iter()
                    .map(|node| node_id(node, "Services"))
                    .collect::<Result<_>>()?;
                Ok(Service {
                    name: socket_name(&service.name)?,
                    port: service.port,
                    nodes,
                })
            })
            .collect()
    }

    /// Whether this node serves the network's services on addresses of their own (`noos dns`), the
    /// address and port it answers DNS queries on and whether it answers there now, and
    /// for each name [`Client::services`] lists with a port, in its order, the address the name has
    /// on this device, its port, and whether the node listens there now. No names while it is off.
    ///
    /// Answered from what the node has, without dialling anybody. A node on an older noos answers
    /// [`Error::NodeOutdated`]. See the `dns` module.
    pub async fn dns(&mut self) -> Result<Dns> {
        self.speaks(DNS_LOOKUPS_PROTOCOL)?;

        let dns = match request(&mut self.stream, &self.socket_path, Request::Dns).await? {
            Reply::Dns {
                on,
                address,
                answering,
                services,
            } => Dns {
                on,
                address: address.parse().map_err(|err| {
                    invalid_answer_str(format!("the node reported a bad DNS address: {err}"))
                })?,
                answering,
                services: services
                    .into_iter()
                    .map(|service| {
                        let address = Ipv4Addr::from(service.address);
                        Ok(DnsService {
                            name: socket_name(&service.name)?,
                            address,
                            port: service.port,
                            listening: service.listening,
                        })
                    })
                    .collect::<Result<_>>()?,
            },
            reply => {
                return Err(invalid_answer_str(format!(
                    "the node answered Dns with {reply:?}"
                )));
            }
        };

        Ok(dns)
    }

    /// Turn on, with `true`, or off, with `false`, serving the network's services on addresses of
    /// their own on this device (`noos dns on`, `noos dns off`), as it may be already.
    ///
    /// The node keeps the choice across restarts. Once it is on, the node listens on each name's
    /// address and port within 10 seconds, and answers DNS queries of the names on the address in
    /// [`Config::dns_address`](crate::Config::dns_address). Turning it off stops the answering at
    /// once: the query listeners end, and the connections they took end with them, while the
    /// streams the name listeners forward stay open. A node on an older noos answers
    /// [`Error::NodeOutdated`]. See the `dns` module.
    pub async fn set_dns(&mut self, on: bool) -> Result<()> {
        self.speaks(DNS_PROTOCOL)?;

        match request(&mut self.stream, &self.socket_path, Request::SetDns { on }).await? {
            Reply::DnsSet => Ok(()),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered SetDns with {reply:?}"
            ))),
        }
    }

    /// This node's name (`noos name`), or `None` when it has none.
    ///
    /// Until its owner sets or clears one, that is the name its hostname gave it as it started:
    /// see [`NodeName::from_hostname`].
    pub async fn name(&mut self) -> Result<Option<NodeName>> {
        let named = self.names().await?;

        Ok(named
            .into_iter()
            .find(|named| named.node == self.node)
            .map(|named| named.name))
    }

    /// Give this node the name `name`, or with `None` clear its name (`noos name <NAME>`, `noos
    /// name --clear`).
    ///
    /// The node keeps it across restarts, so a name set or cleared stays so and its hostname
    /// doesn't come back, and every member learns it within 10 seconds while both run and can
    /// reach each other, or when it next reaches this node.
    pub async fn set_name(&mut self, name: Option<&NodeName>) -> Result<()> {
        self.speaks(NAMES_PROTOCOL)?;

        let asked = Request::SetName {
            name: name.map(std::string::ToString::to_string),
        };
        match request(&mut self.stream, &self.socket_path, asked).await? {
            Reply::NameSet => Ok(()),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered SetName with {reply:?}"
            ))),
        }
    }

    /// The name of every node in this node's network that has one: this node's own, and each
    /// member's as it last gave it, for every member this node lists, ordered by node ID.
    ///
    /// A node with no name is left out, and so is a member on noos 0.1.33 or earlier, which gives
    /// none. A node in no network reports its own name alone. Answered without dialling anyone,
    /// like [`Client::network`].
    pub async fn names(&mut self) -> Result<Vec<NamedNode>> {
        self.speaks(NAMES_PROTOCOL)?;

        let nodes = match request(&mut self.stream, &self.socket_path, Request::Names).await? {
            Reply::Names { nodes } => nodes,
            reply => {
                return Err(invalid_answer_str(format!(
                    "the node answered Names with {reply:?}"
                )));
            }
        };

        nodes
            .into_iter()
            .map(|reported| {
                let node = node_id(&reported.node, "Names")?;
                let name = reported.name.parse().map_err(|err: Error| {
                    invalid_answer_str(format!("the node reported a bad name: {err}"))
                })?;
                Ok(NamedNode { node, name })
            })
            .collect()
    }

    /// This node's network's name (`noos net name`), or `None` when it has none.
    ///
    /// The name of the latest change to it this node holds, made here or taken from a member: see
    /// the `network_name` module. Answered without dialling anyone, like [`Client::network`].
    ///
    /// Fails with [`Error::NotInNetwork`] when the node is in no network.
    pub async fn network_name(&mut self) -> Result<Option<NetworkName>> {
        self.speaks(NETWORK_NAME_PROTOCOL)?;

        match request(&mut self.stream, &self.socket_path, Request::NetworkName).await? {
            Reply::NetworkName { name } => match name {
                Some(text) => text.parse().map(Some).map_err(|err: Error| {
                    invalid_answer_str(format!("the node reported a bad network name: {err}"))
                }),
                None => Ok(None),
            },
            Reply::Failed(Failure::NotInNetwork) => Err(Error::NotInNetwork),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered NetworkName with {reply:?}"
            ))),
        }
    }

    /// Give this node's network the name `name`, or with `None` clear its name (`noos net name
    /// <NAME>`, `noos net name --clear`).
    ///
    /// The node records the change with a new stamp, keeps it across restarts, and gives it to
    /// every member it reaches, each of which passes it on, so every member learns it within 10
    /// seconds while they can reach each other. Clearing a network that has no name is no failure.
    ///
    /// Fails with [`Error::NotInNetwork`] when the node is in no network, and changes nothing.
    pub async fn set_network_name(&mut self, name: Option<&NetworkName>) -> Result<()> {
        self.speaks(NETWORK_NAME_PROTOCOL)?;

        let asked = Request::SetNetworkName {
            name: name.map(std::string::ToString::to_string),
        };
        match request(&mut self.stream, &self.socket_path, asked).await? {
            Reply::NetworkNameSet => Ok(()),
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered SetNetworkName with {reply:?}"
            ))),
        }
    }

    /// Fail with [`Error::NodeOutdated`] unless the node speaks `protocol` or later.
    fn speaks(&self, protocol: u32) -> Result<()> {
        if self.protocol < protocol {
            return Err(Error::NodeOutdated {
                protocol: self.protocol,
            });
        }
        Ok(())
    }
}

/// The first protocol version a node answers [`Request::Expose`], [`Request::Unexpose`],
/// [`Request::Exposed`] and [`Request::Forward`] in.
const SOCKETS_PROTOCOL: u32 = 9;

/// The first protocol version a node answers [`Request::ExposeTcp`] in.
const TCP_PROTOCOL: u32 = 10;

/// The first protocol version a node answers [`Request::PingWithKeyExchange`] in.
const KEY_EXCHANGE_PROTOCOL: u32 = 11;

/// The first protocol version a node answers [`Request::Services`] in.
const SERVICES_PROTOCOL: u32 = 12;

/// The first protocol version a node answers [`Request::AcceptRuns`], [`Request::AcceptRunsAdd`],
/// [`Request::AcceptRunsRemove`] and [`Request::Run`] in.
const RUNS_PROTOCOL: u32 = 13;

/// The first protocol version a node answers [`Request::RunHere`] in.
const HERE_PROTOCOL: u32 = 14;

/// The first protocol version a node answers [`Request::Connect`] in.
const CONNECT_PROTOCOL: u32 = 15;

/// The half of a `noos connect` join that sends the socket its standard input. Dropping it, with
/// its [`ConnectOutput`], ends the join.
#[derive(Debug)]
pub struct ConnectInput {
    writer: WriteHalf<ClientStream>,
}

/// The half of a `noos connect` join that reports what the socket sends.
#[derive(Debug)]
pub struct ConnectOutput {
    reader: ReadHalf<ClientStream>,
}

/// What a `noos connect`'s socket sends, as [`ConnectOutput::next`] reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectEvent {
    /// Bytes the socket sent.
    Bytes(Vec<u8>),
    /// The socket's side closed, after every byte it sent.
    Closed,
}

/// How much of the standard input goes in one piece: well within a frame, so a piece fits one.
const CONNECT_CHUNK: usize = 32 * 1024;

impl ConnectInput {
    /// Send `bytes` to the socket, in pieces the node's frames hold, as the standard input gave
    /// them.
    pub async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        for chunk in bytes.chunks(CONNECT_CHUNK) {
            frame::send(
                &mut self.writer,
                &protocol::ConnectInput::Bytes(chunk.to_vec()),
            )
            .await?;
        }
        Ok(())
    }

    /// Say standard input ended: the socket's side reads its end, and goes on sending what it
    /// has while the command still reads.
    pub async fn end(&mut self) -> Result<()> {
        frame::send(&mut self.writer, &protocol::ConnectInput::End).await
    }
}

impl ConnectOutput {
    /// What the socket sent next. After [`ConnectEvent::Closed`], nothing more comes.
    ///
    /// Fails when the node hung up before the socket's side closed: the join ended without its
    /// end, and there is nothing more to read.
    pub async fn next(&mut self) -> Result<ConnectEvent> {
        match frame::recv(&mut self.reader).await? {
            Some(protocol::ConnectOutput::Bytes(bytes)) => Ok(ConnectEvent::Bytes(bytes)),
            Some(protocol::ConnectOutput::Closed) => Ok(ConnectEvent::Closed),
            None => Err(Error::Io(io::Error::other(
                "the connection to the socket closed",
            ))),
        }
    }
}

/// The first protocol version a node answers [`Request::Names`] and [`Request::SetName`] in.
const NAMES_PROTOCOL: u32 = 16;

/// The first protocol version a node answers [`Request::Dns`] and [`Request::SetDns`] in.
const DNS_PROTOCOL: u32 = 17;

/// The first protocol version a node answers [`Request::Dns`] with the address and port it
/// answers DNS queries on, and whether it answers them now.
const DNS_LOOKUPS_PROTOCOL: u32 = 19;

/// The first protocol version a node answers [`Request::NetworkName`] and
/// [`Request::SetNetworkName`] in.
const NETWORK_NAME_PROTOCOL: u32 = 18;

/// How long a [`Client::resources`] request is allowed for: a node that just started may
/// still be reading its machine, which takes at most 20 seconds, before it can answer.
pub const RESOURCES_REQUEST_TIMEOUT: Duration =
    Duration::from_secs(LOCAL_REQUEST_TIMEOUT.as_secs() + PROBE_LIMIT.as_secs());

/// The first protocol version a node answers [`Request::Resources`] in.
const RESOURCES_PROTOCOL: u32 = 6;

/// The first protocol version a node answers [`Request::Remove`] in.
const REMOVE_PROTOCOL: u32 = 7;

/// The first protocol version a node answers [`Request::Usage`] in.
const USAGE_PROTOCOL: u32 = 8;

/// One request and its answer, on a connection to a local node.
async fn request(stream: &mut ClientStream, socket: &Path, request: Request) -> Result<Reply> {
    request_within(stream, socket, request, LOCAL_REQUEST_TIMEOUT).await
}

/// One request and its answer, allowing `after` for it.
///
/// The socket is on this machine, so a request a node answers from its own state should
/// never need the full [`LOCAL_REQUEST_TIMEOUT`]: it is there so a command cannot hang
/// forever on a node that is wedged.
async fn request_within(
    stream: &mut ClientStream,
    socket: &Path,
    request: Request,
    after: Duration,
) -> Result<Reply> {
    let answered = timeout(after, async {
        frame::send(stream, &request).await?;
        frame::recv(stream).await
    })
    .await
    .map_err(|_elapsed| Error::Timeout { after })??;

    answered.ok_or_else(|| Error::NodeNotRunning {
        socket: socket.to_owned(),
    })
}

/// The [`Error`] a [`Failure`] the node reported stands for. A failure that names a node
/// with bytes that are not a node ID is an answer this client cannot use, which is the `Err`.
fn failure_error(failure: Failure) -> Result<Error> {
    Ok(match failure {
        Failure::AlreadyInNetwork { network } => Error::AlreadyInNetwork {
            network: NetworkId::from_bytes(network),
        },
        Failure::Rejected { node, reason } => Error::Rejected {
            node: node_id(&node, "Rejected")?,
            reason,
        },
        Failure::Unreachable { node, reason } => Error::Unreachable {
            node: node_id(&node, "Unreachable")?,
            reason,
        },
        Failure::NotMember { node } => Error::NotMember {
            node: node_id(&node, "NotMember")?,
        },
        Failure::NotInNetwork => Error::NotInNetwork,
        Failure::RemoveSelf => Error::RemoveSelf,
        Failure::Removed { node } => Error::Removed {
            node: node_id(&node, "Removed")?,
        },
        Failure::Timeout { after } => Error::Timeout { after },
        Failure::InsideDataDir { path } => Error::InsideDataDir {
            path: PathBuf::from(path),
        },
        Failure::NotExposed { name } => Error::NotExposed {
            name: socket_name(&name)?,
        },
        Failure::DoesNotExpose { node, name } => Error::DoesNotExpose {
            node: node_id(&node, "DoesNotExpose")?,
            name: socket_name(&name)?,
        },
        Failure::CouldNotConnect { node, name } => Error::CouldNotConnect {
            node: node_id(&node, "CouldNotConnect")?,
            name: socket_name(&name)?,
        },
        Failure::DoesNotAcceptRuns { node } => Error::DoesNotAcceptRuns {
            node: node_id(&node, "DoesNotAcceptRuns")?,
        },
        Failure::CouldNotStart { node } => Error::CouldNotStart {
            node: node_id(&node, "CouldNotStart")?,
        },
        Failure::NotAllowedToRun { node } => Error::NotAllowedToRun {
            node: node_id(&node, "NotAllowedToRun")?,
        },
        Failure::Io { message } => Error::Io(io::Error::other(message)),
    })
}

/// A node ID off the wire, named for the failure it came with.
fn node_id(bytes: &[u8; 32], what: &str) -> Result<NodeId> {
    EndpointId::from_bytes(bytes)
        .map(NodeId::from)
        .map_err(|err| {
            invalid_answer_str(format!(
                "the node reported {what} with a bad node id: {err}"
            ))
        })
}

/// A socket name off the wire.
fn socket_name(name: &str) -> Result<SocketName> {
    name.parse()
        .map_err(|err: Error| invalid_answer_str(format!("the node reported a bad name: {err}")))
}

/// A node answered with something this client cannot use.
fn invalid_answer(err: iroh::KeyParsingError) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, err))
}

/// The same, for a reply of the wrong shape.
fn invalid_answer_str(message: String) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, message))
}
