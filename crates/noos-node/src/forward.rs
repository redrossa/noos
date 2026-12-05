//! How a member reaches a Unix socket another node exposes, and how the bytes travel.
//!
//! # The problem
//!
//! A program on a laptop wants to talk to a Unix socket on forge as if it were local. The laptop
//! can't connect to a file on forge, so the bytes go through both nodes:
//!
//! ```text
//! program  <->  noos forward  <->  laptop node  <== iroh ==>  forge node  <->  socket
//!          local.sock        local socket       noos/forward/1         the exposed path
//! ```
//!
//! `noos forward` asks its own node, on the node's local socket, for a connection to
//! `<NODE_ID>:<NAME>`; that node dials the member on `noos/forward/1`, and the member connects
//! to the path it exposed as that name. Each connection a program makes is a connection of its
//! own the whole way, so closing or breaking one leaves the others alone.
//!
//! # The protocol
//!
//! `noos/forward/1`, apart from the other protocols so that a node on noos 0.1.12 or earlier,
//! which doesn't speak it, refuses the dial and nothing else changes for it. One connection per
//! forwarded connection, one stream on it:
//!
//! ```text
//! dialler                                answerer
//! Open { network, name }           ->    the dialler is a member, so it connects to name's socket
//!                                  <-    Connected
//! the socket's bytes, both ways, until either end closes
//! ```
//!
//! The answerer answers `NotExposed` for a name it doesn't expose, and `CouldNotConnect` for one
//! it couldn't connect to, or won't (see [`sockets`](crate::sockets)), and then nothing more. A
//! dialler that isn't a member of the answerer's network, or claims another network, is closed
//! on with a reason before the answerer looks at the name, as the other protocols do.
//!
//! # Telling a member that doesn't speak it from one that isn't there
//!
//! Both fail the dial. So before it dials `noos/forward/1`, a node reaches the member the way a
//! ping does, on the member protocol: a member that can't be reached that way is unreachable, one
//! that closes it because it doesn't list this node is refusing it, and one that answers it and
//! then refuses `noos/forward/1` doesn't expose anything.
//!
//! # Closing
//!
//! Bytes go both ways until either end closes. Then the bytes that end wrote are delivered, and
//! the other end is closed. On the iroh side that takes some care, because closing a connection
//! drops whatever is still on its way: the side whose own end closed finishes its stream and
//! waits, and the side that reads that finish, having passed every byte on, is the one that
//! closes the connection.

// A Windows node answers the protocol, exposing nothing, and never dials it: its commands don't
// forward, since there are no Unix sockets to serve there.
#![cfg_attr(not(unix), allow(dead_code))]

use std::{sync::Arc, time::Duration};

use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{Connection, ConnectionError, RecvStream, SendStream, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::{Instant, timeout, timeout_at},
};

use crate::{
    NetworkId, NodeId, frame,
    network_store::NetworkStore,
    protocol::Failure,
    remote,
    sockets::{ExposedStore, Refusal},
};

/// The ALPN a member forwards an exposed socket on.
pub(crate) const FORWARD_ALPN: &[u8] = b"noos/forward/1";

/// How long an answerer waits for the dialler's `Open`.
const OPEN_LIMIT: Duration = Duration::from_secs(10);

/// How long a dialler waits to read why a connection it was refused on was closed.
const REASON_WAIT: Duration = Duration::from_secs(1);

/// Why a node closed a forward connection: the dialler is not a member of its network.
const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// The reason sent with [`CLOSE_NOT_MEMBER`].
const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// Why a node hung up on a forward connection: it is over.
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// How much of a socket's bytes is read at once.
const CHUNK: usize = 64 * 1024;

/// A message on `noos/forward/1`. After [`Connected`](ForwardMessage::Connected) the stream
/// carries the socket's bytes and no more messages.
#[derive(Debug, Serialize, Deserialize)]
enum ForwardMessage {
    /// What the dialler sends first: the network it claims to be a member of, and the name of
    /// the socket it wants.
    Open {
        network: [u8; NetworkId::LEN],
        name: String,
    },
    /// "Joined": from here on, the stream is the socket's.
    Connected,
    /// "I don't expose that name."
    NotExposed,
    /// "I expose it, and couldn't connect to it."
    CouldNotConnect,
}

/// `noos/forward/1`, as the answerer: members of this node's network only, and only to the
/// sockets this node exposes.
#[derive(Debug, Clone)]
pub(crate) struct ForwardHandler {
    network: Arc<NetworkStore>,
    exposed: Arc<ExposedStore>,
}

impl ForwardHandler {
    pub(crate) fn new(network: Arc<NetworkStore>, exposed: Arc<ExposedStore>) -> Self {
        Self { network, exposed }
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

        // Membership first, before the name is looked at: a stranger learns nothing about what
        // this node exposes.
        let same_network = self.network.network_id() == Some(NetworkId::from_bytes(network));
        if !same_network || self.network.membership(remote).is_none() {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        }

        // Windows has no Unix sockets, so there is nothing to expose there.
        #[cfg(not(unix))]
        {
            let _ = (&self.exposed, name, recv);
            refuse(&connection, send, Refusal::NotExposed).await;
            Ok(())
        }

        #[cfg(unix)]
        {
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
}

impl ForwardHandler {
    /// Say the connection is joined to `socket`, and carry its bytes until either end closes.
    #[cfg(unix)]
    async fn connected(
        &self,
        connection: &Connection,
        socket: tokio::net::UnixStream,
        mut send: SendStream,
        recv: RecvStream,
    ) {
        if frame::send(&mut send, &ForwardMessage::Connected)
            .await
            .is_err()
        {
            return;
        }
        carry(connection, socket, send, recv).await;
        connection.close(CLOSE_DONE, b"done");
    }
}

/// Answer `refusal`, and hold the connection until the dialler hangs up, which it does once it
/// has the answer: closing first is how an answer that was sent turns into one that never
/// arrived.
async fn refuse(connection: &Connection, mut send: SendStream, refusal: Refusal) {
    let answer = match refusal {
        Refusal::NotExposed => ForwardMessage::NotExposed,
        Refusal::CouldNotConnect => ForwardMessage::CouldNotConnect,
    };
    let _ = frame::send(&mut send, &answer).await;
    let _ = send.finish();
    let _ = timeout(OPEN_LIMIT, connection.closed()).await;
}

/// A connection to the socket `name` that `member` exposes, ready for its bytes: the iroh
/// connection, and the stream on it the bytes travel on. See [the module](self).
///
/// `member` is the address this node's record holds for it. Everything up to the answer is
/// bounded by `limit`.
pub(crate) async fn open(
    endpoint: &Endpoint,
    members: &remote::MemberHandler,
    member: &EndpointAddr,
    network: NetworkId,
    name: &str,
    limit: Duration,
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

    // Whether the member is there and counts this node as a member, which the member protocol
    // says, and keeps, for a while, for the next forward.
    members
        .connection(endpoint, member, limit)
        .await
        .map_err(|failure| match failure {
            Failure::Timeout { .. } => unreachable("the member did not answer"),
            failure => failure,
        })?;

    // It is there, so a dial it refuses is a protocol it doesn't speak.
    let connection =
        match timeout_at(deadline, endpoint.connect(member.clone(), FORWARD_ALPN)).await {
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
        Ok(Some((_, _, ForwardMessage::Open { .. }))) | Ok(None) | Err(_) => {
            match refusal(&connection).await {
                Some(reason) => Failure::Rejected { node, reason },
                None => unreachable("the member did not answer"),
            }
        }
    };
    connection.close(CLOSE_DONE, b"done");

    Err(failure)
}

/// Why the answerer closed `connection` on this node, if it refused it as not a member.
async fn refusal(connection: &Connection) -> Option<String> {
    let closed = timeout(REASON_WAIT, connection.closed()).await.ok()?;
    match closed {
        ConnectionError::ApplicationClosed(close) if close.error_code == CLOSE_NOT_MEMBER => {
            Some(String::from_utf8_lossy(close.reason.as_ref()).into_owned())
        }
        _ => None,
    }
}

/// Carry bytes between `local` and the stream `send` and `recv` are, on `connection`, until either
/// end closes: see [closing](self#closing). The caller closes the connection afterwards.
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
        // The far end closes the connection once it has passed on every byte of this stream.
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

/// Carry bytes between `a` and `b`, both ways, until either end closes; then the bytes that end
/// wrote are delivered, and both are closed.
///
/// What `noos forward` does with each connection to the socket it serves, and what a node does
/// with a connection to its own exposed socket.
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

/// Copy `from` to `to` until `from` ends or either fails, each chunk written in full before the
/// next is read, so nothing read is left behind.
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
