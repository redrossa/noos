use std::{sync::Arc, time::Duration};

use iroh::{
    EndpointAddr,
    endpoint::{Connection, ConnectionError, RecvStream, SendStream, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::{Instant, timeout, timeout_at},
};

use crate::{
    NetworkId, NodeId, frame, key_exchange,
    local::ServerStream,
    network_store::NetworkStore,
    protocol::{self, Failure},
    remote,
    sockets::{Duplex, ExposedStore, Refusal},
};

pub(crate) const FORWARD_ALPN: &[u8] = b"noos/forward/1";

pub(crate) const CONNECT_ALPN: &[u8] = b"noos/forward/2";

const OPEN_LIMIT: Duration = Duration::from_secs(10);

const REASON_WAIT: Duration = Duration::from_secs(1);

const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

const CLOSE_DONE: VarInt = VarInt::from_u32(0);

const CHUNK: usize = 64 * 1024;

#[derive(Debug, Serialize, Deserialize)]
enum ForwardMessage {
    Open {
        network: [u8; NetworkId::LEN],
        name: String,
    },
    Connected,
    NotExposed,
    CouldNotConnect,
}

#[derive(Debug, Clone)]
pub(crate) struct ForwardHandler {
    network: Arc<NetworkStore>,
    exposed: Arc<ExposedStore>,
    half: bool,
}

impl ForwardHandler {
    pub(crate) fn new(network: Arc<NetworkStore>, exposed: Arc<ExposedStore>, alpn: &[u8]) -> Self {
        Self {
            network,
            exposed,
            half: alpn == CONNECT_ALPN,
        }
    }
}

impl ProtocolHandler for ForwardHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        let opened = timeout(OPEN_LIMIT, async {
            let (send, mut recv) = connection.accept_bi().await.ok()?;
            let message = frame::recv(&mut recv).await.ok()??;
            Some((send, recv, message))
        })
        .await;
        let Ok(Some((send, recv, ForwardMessage::Open { network, name }))) = opened else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };

        let same_network = self.network.network_id() == Some(NetworkId::from_bytes(network));
        if !same_network || self.network.membership(remote).is_none() {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        }

        let socket = match self.exposed.connect(&name).await {
            Ok(socket) => socket,
            Err(refusal) => {
                refuse(&connection, send, refusal).await;
                return Ok(());
            }
        };
        self.connected(&connection, socket, send, recv).await;
        Ok(())
    }
}

impl ForwardHandler {
    async fn connected(
        &self,
        connection: &Connection,
        socket: Box<dyn Duplex>,
        mut send: SendStream,
        recv: RecvStream,
    ) {
        if frame::send(&mut send, &ForwardMessage::Connected)
            .await
            .is_err()
        {
            return;
        }
        if self.half {
            carry_half(connection, socket, send, recv).await;
        } else {
            carry(connection, socket, send, recv).await;
        }
        connection.close(CLOSE_DONE, b"done");
    }
}

async fn refuse(connection: &Connection, mut send: SendStream, refusal: Refusal) {
    let answer = match refusal {
        Refusal::NotExposed => ForwardMessage::NotExposed,
        Refusal::CouldNotConnect => ForwardMessage::CouldNotConnect,
    };
    let _ = frame::send(&mut send, &answer).await;
    let _ = send.finish();
    let _ = timeout(OPEN_LIMIT, connection.closed()).await;
}

pub(crate) async fn open(
    dialler: remote::Dialler<'_>,
    member: &EndpointAddr,
    network: NetworkId,
    name: &str,
    limit: Duration,
    alpn: &[u8],
) -> Result<(Connection, SendStream, RecvStream), Failure> {
    let node = *member.id.as_bytes();
    let deadline = Instant::now() + limit;
    let unreachable = |reason: &str| Failure::Unreachable {
        node,
        reason: reason.to_owned(),
    };
    let does_not_expose = || Failure::DoesNotExpose {
        node,
        name: name.to_owned(),
    };

    dialler
        .members
        .connection(dialler.endpoint, member, limit)
        .await
        .map_err(|failure| match failure {
            Failure::Timeout { .. } => unreachable("the member did not answer"),
            failure => failure,
        })?;

    let connection = match timeout_at(
        deadline,
        key_exchange::connect(dialler.endpoint, dialler.dialled, member.clone(), alpn),
    )
    .await
    {
        Ok(Ok(connection)) => connection,
        Ok(Err(_refused)) => return Err(does_not_expose()),
        Err(_expired) => return Err(unreachable("no connection within the limit")),
    };

    let asked = timeout_at(deadline, async {
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        let open = ForwardMessage::Open {
            network: *network.as_bytes(),
            name: name.to_owned(),
        };
        frame::send(&mut send, &open).await.ok()?;
        let answer = frame::recv(&mut recv).await.ok()??;
        Some((send, recv, answer))
    })
    .await;

    let failure = match asked {
        Ok(Some((send, recv, ForwardMessage::Connected))) => return Ok((connection, send, recv)),
        Ok(Some((_, _, ForwardMessage::NotExposed))) => does_not_expose(),
        Ok(Some((_, _, ForwardMessage::CouldNotConnect))) => Failure::CouldNotConnect {
            node,
            name: name.to_owned(),
        },
        Ok(Some((_, _, ForwardMessage::Open { .. })) | None) | Err(_) => {
            match refusal(&connection).await {
                Some(reason) => Failure::Rejected { node, reason },
                None => unreachable("the member did not answer"),
            }
        }
    };
    connection.close(CLOSE_DONE, b"done");

    Err(failure)
}

async fn refusal(connection: &Connection) -> Option<String> {
    let closed = timeout(REASON_WAIT, connection.closed()).await.ok()?;
    match closed {
        ConnectionError::ApplicationClosed(close) if close.error_code == CLOSE_NOT_MEMBER => {
            Some(String::from_utf8_lossy(close.reason.as_ref()).into_owned())
        }
        _ => None,
    }
}

pub(crate) async fn carry<S>(
    connection: &Connection,
    local: S,
    mut send: SendStream,
    mut recv: RecvStream,
) where
    S: AsyncRead + AsyncWrite,
{
    let (mut local_read, mut local_write) = tokio::io::split(local);

    let outward = async {
        copy(&mut local_read, &mut send).await;
        let _ = send.finish();
        let _ = connection.closed().await;
    };
    let inward = async {
        copy(&mut recv, &mut local_write).await;
        let _ = local_write.shutdown().await;
    };

    tokio::select! {
        () = outward => (),
        () = inward => (),
    }
}

pub(crate) async fn carry_half(
    connection: &Connection,
    socket: Box<dyn Duplex>,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let (mut socket_read, mut socket_write) = tokio::io::split(socket);

    let inward = async {
        let mut chunk = vec![0; CHUNK];
        loop {
            match recv.read(&mut chunk).await {
                Ok(Some(read)) => {
                    if socket_write.write_all(&chunk[..read]).await.is_err() {
                        return;
                    }
                }
                Ok(None) => {
                    let _ = socket_write.shutdown().await;
                    let _ = connection.closed().await;
                    return;
                }
                Err(_) => return,
            }
        }
    };
    let outward = async {
        let mut chunk = vec![0; CHUNK];
        loop {
            match socket_read.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if send.write_all(&chunk[..read]).await.is_err() {
                        return;
                    }
                }
            }
        }
        let _ = send.finish();
        let _ = connection.closed().await;
    };

    tokio::select! {
        () = inward => {
        }
        () = outward => (),
    }
}

pub(crate) async fn carry_connect<R, W>(stream: &mut ServerStream, mut source: R, mut sink: W)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let (mut command_read, mut command_write) = tokio::io::split(&mut *stream);

    let input = async {
        loop {
            match frame::recv(&mut command_read).await {
                Ok(Some(protocol::ConnectInput::Bytes(bytes))) => {
                    if sink.write_all(&bytes).await.is_err() {
                        return;
                    }
                }
                Ok(Some(protocol::ConnectInput::End)) => {
                    let _ = sink.shutdown().await;
                    while let Ok(Some(_)) =
                        frame::recv::<_, protocol::ConnectInput>(&mut command_read).await
                    {
                    }
                    return;
                }
                Ok(None) | Err(_) => return,
            }
        }
    };
    let output = async {
        let mut chunk = vec![0; CHUNK];
        loop {
            match source.read(&mut chunk).await {
                Ok(0) => return closed(&mut command_write).await,
                Err(err) if is_reset(&err) => return closed(&mut command_write).await,
                Ok(read) => {
                    for part in chunk[..read].chunks(frame::MAX_PAYLOAD) {
                        let sent = protocol::ConnectOutput::Bytes(part.to_vec());
                        if frame::send(&mut command_write, &sent).await.is_err() {
                            return;
                        }
                    }
                }
                Err(_) => return,
            }
        }
    };

    tokio::select! {
        () = input => {
        }
        () = output => (),
    }
}

async fn closed<W: AsyncWrite + Unpin>(command_write: &mut W) {
    let _ = frame::send(command_write, &protocol::ConnectOutput::Closed).await;
}

fn is_reset(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
    )
}

pub async fn join_streams<A, B>(a: A, b: B)
where
    A: AsyncRead + AsyncWrite,
    B: AsyncRead + AsyncWrite,
{
    let (mut a_read, mut a_write) = tokio::io::split(a);
    let (mut b_read, mut b_write) = tokio::io::split(b);

    let a_to_b = async {
        copy(&mut a_read, &mut b_write).await;
        let _ = b_write.shutdown().await;
    };
    let b_to_a = async {
        copy(&mut b_read, &mut a_write).await;
        let _ = a_write.shutdown().await;
    };

    tokio::select! {
        () = a_to_b => (),
        () = b_to_a => (),
    }
}

async fn copy<R, W>(from: &mut R, to: &mut W)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut chunk = vec![0; CHUNK];
    loop {
        let read = match from.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        if to.write_all(&chunk[..read]).await.is_err() {
            return;
        }
    }
}
