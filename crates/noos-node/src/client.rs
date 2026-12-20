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

pub const LOCAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

pub const JOIN_REQUEST_TIMEOUT: Duration = Duration::from_secs(35);

pub const PING_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

pub const LEAVE_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub struct Client {
    socket_path: PathBuf,
    stream: ClientStream,
    node: NodeId,
    protocol: u32,
    runs: PathBuf,
}

impl Client {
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

    #[must_use]
    pub fn node_id(&self) -> NodeId {
        self.node
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        request(&mut self.stream, &self.socket_path, Request::Shutdown).await?;
        Ok(())
    }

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
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Join with {reply:?}"
            ))),
        }
    }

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

    pub async fn resources(&mut self) -> Result<Resources> {
        if self.protocol < RESOURCES_PROTOCOL {
            return Err(Error::NodeOutdated {
                protocol: self.protocol,
            });
        }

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
            Reply::Failed(failure) => Err(failure_error(failure)?),
            reply => Err(invalid_answer_str(format!(
                "the node answered Ping with {reply:?}"
            ))),
        }
    }
}

impl Client {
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

    pub async fn name(&mut self) -> Result<Option<NodeName>> {
        let named = self.names().await?;

        Ok(named
            .into_iter()
            .find(|named| named.node == self.node)
            .map(|named| named.name))
    }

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

    fn speaks(&self, protocol: u32) -> Result<()> {
        if self.protocol < protocol {
            return Err(Error::NodeOutdated {
                protocol: self.protocol,
            });
        }
        Ok(())
    }
}

const SOCKETS_PROTOCOL: u32 = 9;

const TCP_PROTOCOL: u32 = 10;

const KEY_EXCHANGE_PROTOCOL: u32 = 11;

const SERVICES_PROTOCOL: u32 = 12;

const RUNS_PROTOCOL: u32 = 13;

const HERE_PROTOCOL: u32 = 14;

const CONNECT_PROTOCOL: u32 = 15;

#[derive(Debug)]
pub struct ConnectInput {
    writer: WriteHalf<ClientStream>,
}

#[derive(Debug)]
pub struct ConnectOutput {
    reader: ReadHalf<ClientStream>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectEvent {
    Bytes(Vec<u8>),
    Closed,
}

const CONNECT_CHUNK: usize = 32 * 1024;

impl ConnectInput {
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

    pub async fn end(&mut self) -> Result<()> {
        frame::send(&mut self.writer, &protocol::ConnectInput::End).await
    }
}

impl ConnectOutput {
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

const NAMES_PROTOCOL: u32 = 16;

const DNS_PROTOCOL: u32 = 17;

const DNS_LOOKUPS_PROTOCOL: u32 = 19;

const NETWORK_NAME_PROTOCOL: u32 = 18;

pub const RESOURCES_REQUEST_TIMEOUT: Duration =
    Duration::from_secs(LOCAL_REQUEST_TIMEOUT.as_secs() + PROBE_LIMIT.as_secs());

const RESOURCES_PROTOCOL: u32 = 6;

const REMOVE_PROTOCOL: u32 = 7;

const USAGE_PROTOCOL: u32 = 8;

async fn request(stream: &mut ClientStream, socket: &Path, request: Request) -> Result<Reply> {
    request_within(stream, socket, request, LOCAL_REQUEST_TIMEOUT).await
}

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

fn node_id(bytes: &[u8; 32], what: &str) -> Result<NodeId> {
    EndpointId::from_bytes(bytes)
        .map(NodeId::from)
        .map_err(|err| {
            invalid_answer_str(format!(
                "the node reported {what} with a bad node id: {err}"
            ))
        })
}

fn socket_name(name: &str) -> Result<SocketName> {
    name.parse()
        .map_err(|err: Error| invalid_answer_str(format!("the node reported a bad name: {err}")))
}

fn invalid_answer(err: iroh::KeyParsingError) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, err))
}

fn invalid_answer_str(message: String) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, message))
}
