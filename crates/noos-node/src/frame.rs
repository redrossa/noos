//! The framing every protocol in this crate puts its messages in: one message per
//! frame, a 4-byte big-endian length, then that many bytes of [`postcard`].
//!
//! The length comes first so a reader knows how much to take without the encoding having
//! to be self-delimiting, and postcard keeps the messages small and exactly the shapes
//! the Rust types have.
//!
//! Both the [local socket](crate::protocol) and the [iroh protocols](crate::remote) use
//! it, over different transports, because both need the same thing: a stream of messages
//! rather than a stream of bytes.

use std::io;

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{Error, Result};

/// The largest frame either side will accept.
///
/// An oversized length is a corrupt or hostile frame, not a message this crate can
/// answer, so it is refused before anything is allocated.
const MAX_FRAME_LEN: u32 = 64 * 1024;

/// The most bytes a message's body can carry and still fit [`MAX_FRAME_LEN`]. A message's
/// encoding adds a few bytes of its own on top of its bytes, and this leaves room for them.
pub(crate) const MAX_PAYLOAD: usize = MAX_FRAME_LEN as usize - 16;

/// Write one frame: the length of the encoded message, then the message.
pub(crate) async fn send<W, M>(writer: &mut W, message: &M) -> Result<()>
where
    W: AsyncWrite + Unpin,
    M: Serialize,
{
    let body = postcard::to_allocvec(message).map_err(frame_error)?;
    send_body(writer, body).await
}

/// Write one frame holding `message` and then `tail`: what a protocol adds to a message without
/// changing it, since a node on an older release decodes the message and leaves the rest of the
/// frame unread. [`recv_with_tail`] reads both.
pub(crate) async fn send_with_tail<W, M, T>(writer: &mut W, message: &M, tail: &T) -> Result<()>
where
    W: AsyncWrite + Unpin,
    M: Serialize,
    T: Serialize,
{
    let mut body = postcard::to_allocvec(message).map_err(frame_error)?;
    body.extend(postcard::to_allocvec(tail).map_err(frame_error)?);
    send_body(writer, body).await
}

/// Write the length of `body`, then `body`.
async fn send_body<W>(writer: &mut W, body: Vec<u8>) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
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
    M: DeserializeOwned,
{
    let Some(body) = recv_body(reader).await? else {
        return Ok(None);
    };

    postcard::from_bytes(&body)
        .map(Some)
        .map_err(frame_error)
        .map_err(Error::Io)
}

/// Read one frame that [`send_with_tail`] may have written: its message, and the tail after it,
/// or `None` for the tail when nothing follows the message, as from a node on an older release.
/// A tail that can't be decoded is `None` too.
pub(crate) async fn recv_with_tail<R, M, T>(reader: &mut R) -> Result<Option<(M, Option<T>)>>
where
    R: AsyncRead + Unpin,
    M: DeserializeOwned,
    T: DeserializeOwned,
{
    let Some(body) = recv_body(reader).await? else {
        return Ok(None);
    };

    let (message, rest) = postcard::take_from_bytes(&body)
        .map_err(frame_error)
        .map_err(Error::Io)?;
    let tail = if rest.is_empty() {
        None
    } else {
        postcard::from_bytes(rest).ok()
    };
    Ok(Some((message, tail)))
}

/// One frame's body, or `None` when the other end hung up before a frame.
async fn recv_body<R>(reader: &mut R) -> Result<Option<Vec<u8>>>
where
    R: AsyncRead + Unpin,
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

    Ok(Some(body))
}

/// A frame that could not be encoded or decoded.
fn frame_error(err: postcard::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err)
}

/// A frame whose size this crate refuses.
fn frame_error_str(message: String) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, message))
}
