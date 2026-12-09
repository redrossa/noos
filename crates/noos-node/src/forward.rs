//! How a member reaches a socket another node exposes, a Unix socket or a TCP address, and how
//! the bytes travel.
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
//! to the path or TCP address it exposed as that name. Which of the two it is, and which of the
//! two `noos forward` serves, is each end's own business: the protocol carries only the name. Each connection a program makes is a connection of its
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
//! # `noos connect`
//!
//! `noos connect` joins a command's standard input and output to a socket the same way, on its
//! own ALPN, `noos/forward/2`, apart from `noos/forward/1` so that a node which doesn't speak it
//! refuses the dial and nothing else changes for it: the bytes go the same way, but the dialler's
//! end of standard input ends only what it sends — the socket's side reads its end, while what it
//! still sends goes on to the command — and the command is told, with a last frame on its local
//! connection, when the socket's side has closed. `noos forward` keeps `noos/forward/1` for its
//! own connections, whose closing is as [above](self#closing).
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
    key_exchange::{self, Dialled},
    local::ServerStream,
    network_store::NetworkStore,
    protocol::{self, Failure},
    remote,
    sockets::{Duplex, ExposedStore, Refusal},
};

/// The ALPN a member forwards an exposed socket on, for `noos forward`'s connections: the
/// socket's bytes go both ways until either end closes, and then both are closed.
pub(crate) const FORWARD_ALPN: &[u8] = b"noos/forward/1";

/// The ALPN a member forwards an exposed socket on, for `noos connect`'s: the dialler's end of
/// standard input ends only what it sends, so the socket's side reads its end while what it
/// still sends goes on to the command. See [the module](self#noos-connect).
pub(crate) const CONNECT_ALPN: &[u8] = b"noos/forward/2";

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

/// `noos/forward/1` and `noos/forward/2`, as the answerer: members of this node's network only,
/// and only to the sockets this node exposes.
#[derive(Debug, Clone)]
pub(crate) struct ForwardHandler {
    network: Arc<NetworkStore>,
    exposed: Arc<ExposedStore>,
    /// Whether the dialler's end ends only what it sends, as [`CONNECT_ALPN`] says, and the
    /// whole join ends with it on [`FORWARD_ALPN`].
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

        // Membership first, before the name is looked at: a stranger learns nothing about what
        // this node exposes.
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
    /// Say the connection is joined to `socket`, and carry its bytes until either end closes:
    /// with [`carry`], as [`FORWARD_ALPN`] says, and with [`carry_half`], as [`CONNECT_ALPN`]
    /// says, ending only what the dialler sends when the dialler's stream ends.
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
#[allow(clippy::too_many_arguments)]
pub(crate) async fn open(
    endpoint: &Endpoint,
    dialled: &Dialled,
    members: &remote::MemberHandler,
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
    let connection = match timeout_at(
        deadline,
        key_exchange::connect(endpoint, dialled, member.clone(), alpn),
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

/// Carry bytes between a dialler's connection on [`CONNECT_ALPN`] and the socket it is joined
/// to, with the dialler's end ending only what it sends: what the dialler sends goes to the
/// socket, and its end the socket reads as its own end, while what the socket sends goes on to
/// the dialler until the socket's side closes. That is `noos connect`'s half of the join; on
/// [`FORWARD_ALPN`], [`carry`] does it, closing the socket with the first end to close.
pub(crate) async fn carry_half(
    connection: &Connection,
    socket: Box<dyn Duplex>,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let (mut socket_read, mut socket_write) = tokio::io::split(socket);

    // The dialler's bytes to the socket, and its end the end the socket reads.
    let inward = async {
        let mut chunk = vec![0; CHUNK];
        loop {
            match recv.read(&mut chunk).await {
                Ok(Some(read)) => {
                    if socket_write.write_all(&chunk[..read]).await.is_err() {
                        return;
                    }
                }
                // The dialler finished its stream: the socket reads its end, and still has
                // bytes to send, so this ends only when the dialler goes away, which ends the
                // carry and closes the socket, or the socket's side closes first.
                Ok(None) => {
                    let _ = socket_write.shutdown().await;
                    let _ = connection.closed().await;
                    return;
                }
                Err(_) => return,
            }
        }
    };
    // What the socket sends to the dialler, and its end the end of the carry.
    let outward = async {
        let mut chunk = vec![0; CHUNK];
        loop {
            match socket_read.read(&mut chunk).await {
                Ok(0) => break,
                Ok(read) => {
                    if send.write_all(&chunk[..read]).await.is_err() {
                        return;
                    }
                }
                // The socket's side reset the connection rather than ending it, as Windows may
                // close one: it closed all the same, after every byte read so far.
                Err(_) => break,
            }
        }
        let _ = send.finish();
        // The far end closes the connection once it has passed on every byte of this stream.
        let _ = connection.closed().await;
    };

    tokio::select! {
        _ = inward => {
            // The dialler went away, before or after it finished its stream: there is
            // nothing left to carry, and the socket is closed.
        }
        () = outward => (),
    }
}

/// Carry bytes between the framed connection a `noos connect` command is on and the join's two
/// halves, `source` to read and `sink` to write, for `noos connect` to this node's own socket or
/// to a member's: the command's standard input goes to `sink`, and its end the end `sink` reads
/// while what it still sends goes on; what `source` sends goes to the command, until `source`'s
/// side closes, which the command is told with a last frame.
///
/// The carry ends when `source`'s side closes or the command hangs up; the caller closes what
/// the join is on afterwards.
pub(crate) async fn carry_connect<R, W>(stream: &mut ServerStream, mut source: R, mut sink: W)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let (mut command_read, mut command_write) = tokio::io::split(&mut *stream);

    // What the command sends: its standard input to `sink`, and its end the end `sink` reads.
    let input = async {
        loop {
            match frame::recv(&mut command_read).await {
                Ok(Some(protocol::ConnectInput::Bytes(bytes))) => {
                    if sink.write_all(&bytes).await.is_err() {
                        return;
                    }
                }
                // The command's standard input ended: `sink` reads its end, and `source` still
                // has bytes to send, so this ends only when the command hangs up, which ends the
                // carry, or `source`'s side closes first. Nothing more is passed on until then.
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
    // What `source` sends: to the command, until its side closes, which the command is told.
    let output = async {
        let mut chunk = vec![0; CHUNK];
        loop {
            match source.read(&mut chunk).await {
                // A reset is `source`'s side closing too: this node's own socket reset, as
                // Windows may close one, or a member's stream reset by its side.
                Ok(0) => return closed(&mut command_write).await,
                Err(err) if is_reset(&err) => return closed(&mut command_write).await,
                Ok(read) => {
                    // A read can be over a frame's worth, so it goes in frames the node's
                    // framing holds, in order.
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
            // The command hung up: there is nothing left to carry.
        }
        () = output => (),
    }
}

/// Tell a `noos connect` command, on `command_write`, that the socket's side has closed.
async fn closed<W: AsyncWrite + Unpin>(command_write: &mut W) {
    let _ = frame::send(command_write, &protocol::ConnectOutput::Closed).await;
}

/// Whether `err` is a connection reset rather than ended: a close all the same, without the
/// end of the bytes. A lost connection to a member is not, and fails the join.
fn is_reset(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
    )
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
