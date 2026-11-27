//! The local socket protocol: the frames a [`Client`](crate::Client) and a
//! [`Node`](crate::Node) exchange.
//!
//! One message per frame: a 4-byte big-endian length, then that many bytes of
//! [`postcard`]. The length comes first so a reader knows how much to take without the
//! encoding having to be self-delimiting, and postcard keeps the messages small and
//! exactly the shapes the Rust types have.
//!
//! A connection is asked for one message and answered, and stays open for the next one,
//! so a command needs one connection rather than a handshake per request. Only
//! [`Request::Hello`] and [`Request::Shutdown`] exist today; the commands that do real
//! work add their requests when they are implemented.

use std::io;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{Error, Result};

/// The protocol version a node reports in its [`Reply::Hello`].
///
/// Nothing acts on a mismatch yet; it travels with the reply so that a newer client can
/// report "this node speaks an older protocol" instead of failing on a frame it cannot
/// parse.
pub(crate) const PROTOCOL_VERSION: u32 = 1;

/// The largest frame either side will accept.
///
/// An oversized length is a corrupt or hostile frame, not a message this crate can
/// answer, so it is refused before anything is allocated.
const MAX_FRAME_LEN: u32 = 64 * 1024;

/// A request from [`Client`](crate::Client) to [`Node`](crate::Node).
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Request {
    /// Who is on this socket? Answer with the node ID and the protocol version.
    ///
    /// [`Client::connect`](crate::Client::connect) sends this as its first act, which
    /// is what turns "something answered" into "a node answered".
    Hello,
    /// Stop this node.
    Shutdown,
}

/// A reply from [`Node`](crate::Node) to [`Client`](crate::Client).
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Reply {
    /// The node on this socket.
    Hello {
        /// The node's ID, as the 32 bytes of its ed25519 public key.
        node: [u8; 32],
        /// Which protocol this node speaks: [`PROTOCOL_VERSION`].
        protocol: u32,
    },
    /// A [`Request::Shutdown`] was accepted and the node is stopping.
    Shutdown,
}

/// Write one frame: the length of the encoded message, then the message.
pub(crate) async fn send<W, M>(writer: &mut W, message: &M) -> Result<()>
where
    W: AsyncWrite + Unpin,
    M: Serialize,
{
    let body = postcard::to_allocvec(message).map_err(frame_error)?;

    let len = u32::try_from(body.len()).map_err(|_| {
        frame_error_str(format!(
            "message of {} bytes does not fit a frame",
            body.len()
        ))
    })?;
    if len > MAX_FRAME_LEN {
        return Err(frame_error_str(format!(
            "message of {len} bytes is over the {} byte frame limit",
            MAX_FRAME_LEN,
        )));
    }

    writer
        .write_all(&len.to_be_bytes())
        .await
        .map_err(Error::Io)?;
    writer.write_all(&body).await.map_err(Error::Io)?;
    writer.flush().await.map_err(Error::Io)
}

/// Read one frame.
///
/// `Ok(None)` means the other end hung up: there is no message there, and nothing to
/// answer.
pub(crate) async fn recv<R, M>(reader: &mut R) -> Result<Option<M>>
where
    R: AsyncRead + Unpin,
    M: serde::de::DeserializeOwned,
{
    let mut len = [0u8; 4];
    match reader.read_exact(&mut len).await {
        Ok(_) => (),
        // End of stream where a length was expected: the other end closed.
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(Error::Io(err)),
    }

    let len = u32::from_be_bytes(len);
    if len > MAX_FRAME_LEN {
        return Err(frame_error_str(format!(
            "frame of {len} bytes is over the {} byte frame limit",
            MAX_FRAME_LEN,
        )));
    }

    let mut body = vec![0u8; len as usize];
    reader.read_exact(&mut body).await.map_err(Error::Io)?;

    postcard::from_bytes(&body)
        .map(Some)
        .map_err(frame_error)
        .map_err(Error::Io)
}

/// A frame that could not be encoded or decoded.
fn frame_error(err: postcard::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err)
}

/// A frame whose size this crate refuses.
fn frame_error_str(message: String) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, message))
}
