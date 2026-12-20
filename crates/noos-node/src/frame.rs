use std::io;

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{Error, Result};

const MAX_FRAME_LEN: u32 = 64 * 1024;

pub(crate) const MAX_PAYLOAD: usize = MAX_FRAME_LEN as usize - 16;

pub(crate) struct Chunks<'a, R> {
    from: &'a mut R,
    chunk: Vec<u8>,
}

impl<'a, R: AsyncRead + Unpin> Chunks<'a, R> {
    pub(crate) fn new(from: &'a mut R, size: usize) -> Self {
        Self {
            from,
            chunk: vec![0; size],
        }
    }

    pub(crate) async fn next(&mut self) -> Option<&[u8]> {
        match self.from.read(&mut self.chunk).await {
            Ok(0) | Err(_) => None,
            Ok(read) => Some(&self.chunk[..read]),
        }
    }
}

pub(crate) async fn copy<R, W>(from: &mut R, to: &mut W, size: usize)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut chunks = Chunks::new(from, size);
    while let Some(bytes) = chunks.next().await {
        if to.write_all(bytes).await.is_err() {
            return;
        }
    }
}

pub(crate) async fn send<W, M>(writer: &mut W, message: &M) -> Result<()>
where
    W: AsyncWrite + Unpin,
    M: Serialize,
{
    let body = postcard::to_allocvec(message).map_err(frame_error)?;
    send_body(writer, body).await
}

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
            "message of {len} bytes is over the {MAX_FRAME_LEN} byte frame limit",
        )));
    }

    writer
        .write_all(&len.to_be_bytes())
        .await
        .map_err(Error::Io)?;
    writer.write_all(&body).await.map_err(Error::Io)?;
    writer.flush().await.map_err(Error::Io)
}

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

async fn recv_body<R>(reader: &mut R) -> Result<Option<Vec<u8>>>
where
    R: AsyncRead + Unpin,
{
    let mut len = [0u8; 4];
    match reader.read_exact(&mut len).await {
        Ok(_) => (),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(Error::Io(err)),
    }

    let len = u32::from_be_bytes(len);
    if len > MAX_FRAME_LEN {
        return Err(frame_error_str(format!(
            "frame of {len} bytes is over the {MAX_FRAME_LEN} byte frame limit",
        )));
    }

    let mut body = vec![0u8; len as usize];
    reader.read_exact(&mut body).await.map_err(Error::Io)?;

    Ok(Some(body))
}

fn frame_error(err: postcard::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err)
}

fn frame_error_str(message: String) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, message))
}
