//! A 9P2000.L server, over a Unix socket or TCP, for a tree of files whose contents are computed
//! when each is opened, and of live files the tree answers each read and write of: what the `tree`
//! module serves a node's network as.
//!
//! # The protocol
//!
//! 9P is a request and reply protocol for files, from Plan 9; 9P2000.L is the variant Linux's
//! v9fs speaks, with Linux's errnos and its file attributes. Each message is its size in 4 bytes,
//! its type in one, and a tag in two that pairs a reply with its request, then its fields, all
//! little-endian; a string is its length in 2 bytes and its UTF-8. A client names a file by a
//! fid, a number it picks: `Tattach` makes a fid the root, `Twalk` makes one for a path below
//! another, `Tlopen` opens one, `Tread` and `Treaddir` read it, and `Tclunk` lets it go. A failure
//! is an `Rlerror` with an errno, Linux's number for it whatever system the server is on.
//!
//! ```text
//! client                                  server
//! Tversion 65536 "9P2000.L"         ->
//!                                   <-    Rversion 65536 "9P2000.L"
//! Tattach fid 0                     ->
//!                                   <-    Rattach (root)
//! Twalk 0 -> 1 ["nodes", "<id>"]    ->
//!                                   <-    Rwalk (2 qids)
//! Tlopen 1 O_RDONLY                 ->    contents computed here
//!                                   <-    Rlopen
//! Tread 1 offset 0                  ->
//!                                   <-    Rread "..."
//! ```
//!
//! # What this server does
//!
//! - Every request but `Tversion` and `Tflush` is answered by a task of its own, so a file that
//!   takes long to open, such as a ping, doesn't hold up the others on the connection. Replies
//!   go out through one writer, whole, in the order they are ready.
//! - A file's contents are computed when it is opened, and that open reads them, whatever happens
//!   after. A failure to compute them that isn't "there is no such file" is kept, and answers each
//!   read of that open with its errno, so a client sees it where it reads.
//! - A live file is the tree's to answer instead: each read and write of an open goes to the tree,
//!   which may make a read wait, and what it opened goes once every fid opened as it is let go,
//!   or its connection closes.
//! - Only the files whose mode the tree gives write bits take writes, and only once they are
//!   opened to write: every other write, and every request that would create, remove, rename or
//!   change an attribute, fails with `EACCES`, as opening a read-only file to write or truncate
//!   does. A file that takes writes may be truncated to nothing, which changes nothing, as a
//!   shell's `>` does before it writes. A file opened to read needs read bits in its mode.
//! - A name that isn't there fails a walk with `ENOENT`. A walk of several names that stops part
//!   of the way answers with the names it walked, as 9P has it, and makes no fid.
//! - Directories have mode `0555` and files the mode the tree gives, `0444` unless it says
//!   otherwise, all owned by the user the server runs as, and a file's size is the length of what
//!   opening it reads now; a file the tree says it can't size without acting, such as a ping, has
//!   size 0 until it is opened.
//! - A directory lists its names in order, without `.` and `..`.
//! - On TCP, which any program on the machine can connect to, an attach succeeds only when its
//!   attach name (`aname`) is the server's token, and fails with `EACCES` otherwise. Every request
//!   but `Tversion`, `Tflush` and `Tattach` names a fid that only an attach makes, so a client
//!   that hasn't attached with the token gets `EBADF` for all of them and is served nothing.
//! - `Tflush` stops the request it names, if it is still running, before it is answered, so no
//!   reply to that request comes after the `Rflush`, as 9P requires.

#[cfg(unix)]
use std::path::Path;
use std::{
    collections::HashMap,
    future::Future,
    io,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
    task::{JoinHandle, JoinSet},
};

#[cfg(unix)]
use crate::fs;
use crate::{Error, Result, TreeAddress};

/// The errnos this server answers with: Linux's numbers, as 9P2000.L has them on every platform.
pub(crate) const ENOENT: u32 = 2;
pub(crate) const EIO: u32 = 5;
pub(crate) const EBADF: u32 = 9;
pub(crate) const EACCES: u32 = 13;
pub(crate) const ENOTDIR: u32 = 20;
pub(crate) const EISDIR: u32 = 21;
pub(crate) const EINVAL: u32 = 22;
pub(crate) const ENOSPC: u32 = 28;
pub(crate) const EPIPE: u32 = 32;
pub(crate) const EOPNOTSUPP: u32 = 95;
pub(crate) const EHOSTUNREACH: u32 = 113;

/// What is at a path in a [`Tree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Dir,
    File,
}

/// A tree of files a [`serve`] serves, named by their paths, a name per directory below the root:
/// `[]` is the root, `["nodes", "<id>"]` a directory in it.
pub(crate) trait Tree: Send + Sync + 'static {
    /// What an open live file holds: see [`Contents::Live`]. Dropped when the last fid it was
    /// opened as is let go, or its connection closes.
    type Handle: Send + Sync + 'static;

    /// What is at `path` now, or `None` when nothing is.
    fn kind(&self, path: &[String]) -> Option<Kind>;

    /// The permission bits of the file at `path`: `0o444`, read-only, unless the tree says it
    /// takes writes.
    fn mode(&self, _path: &[String]) -> u32 {
        0o444
    }

    /// The names in the directory at `path`, ordered by name, each with what it is; `None` when
    /// it isn't a directory any more.
    fn list(&self, path: &[String]) -> Option<Vec<(String, Kind)>>;

    /// Open the file at `path` for `access`, which its [`mode`](Self::mode) allows: what it reads,
    /// computed now, or a live file. `None` when it isn't there any more.
    fn open(
        &self,
        path: &[String],
        access: Access,
    ) -> impl Future<Output = Option<Contents<Self::Handle>>> + Send;

    /// What the file at `path` would read, for its size, or `None` for a file that can't be
    /// sized without acting, such as a ping: what opening it does.
    fn peek(&self, path: &[String]) -> impl Future<Output = Option<Vec<u8>>> + Send;

    /// The size of the file at `path` now, for one that isn't open: the length of what
    /// [`peek`](Self::peek) gives, unless the tree can say it without computing that, or `None`
    /// for a file that can't be sized without acting.
    fn size_of(&self, path: &[String]) -> impl Future<Output = Option<u64>> + Send {
        async move { self.peek(path).await.map(|contents| contents.len() as u64) }
    }

    /// Read at most `count` bytes of a live file from `offset`, waiting as long as the file says.
    fn read(
        &self,
        _handle: &Self::Handle,
        _offset: u64,
        _count: u32,
    ) -> impl Future<Output = std::result::Result<Vec<u8>, u32>> + Send {
        std::future::ready(Ok(Vec::new()))
    }

    /// Write `data` to a live file opened to write, and the count it took.
    fn write(
        &self,
        _handle: &Self::Handle,
        _data: Vec<u8>,
    ) -> impl Future<Output = std::result::Result<u32, u32>> + Send {
        std::future::ready(Err(EACCES))
    }

    /// The size of a live file now.
    fn size(&self, _handle: &Self::Handle) -> u64 {
        0
    }
}

/// What a file is opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Access {
    pub(crate) read: bool,
    pub(crate) write: bool,
}

/// What opening a file gives.
pub(crate) enum Contents<H> {
    /// What it reads, computed when it was opened, whatever happens after; or the errno each of
    /// its reads fails with.
    Fixed(std::result::Result<Vec<u8>, u32>),
    /// A file whose reads and writes the tree answers as they come: see [`Tree::read`] and
    /// [`Tree::write`].
    Live(H),
}

/// The largest message this server takes or sends.
const MAX_MSIZE: u32 = 128 * 1024;

/// The bytes before a message's fields: size, type and tag.
const HEADER: u32 = 7;

/// What `Rread` and `Rreaddir` take of a message before their data: the header and the count.
const IO_HEADER: u32 = HEADER + 4;

/// The version this server speaks, and what it answers a client that offers another.
const VERSION: &str = "9P2000.L";
const UNKNOWN: &str = "unknown";

/// A walk takes at most this many names, as 9P has it.
const MAX_WALK: usize = 16;

// Message types: each reply is its request's type plus one.
const RLERROR: u8 = 7;
const TSTATFS: u8 = 8;
const TLOPEN: u8 = 12;
const TLCREATE: u8 = 14;
const TSYMLINK: u8 = 16;
const TMKNOD: u8 = 18;
const TRENAME: u8 = 20;
const TREADLINK: u8 = 22;
const TGETATTR: u8 = 24;
const TSETATTR: u8 = 26;
const TXATTRCREATE: u8 = 32;
const TREADDIR: u8 = 40;
const TFSYNC: u8 = 50;
const TLOCK: u8 = 52;
const TGETLOCK: u8 = 54;
const TLINK: u8 = 70;
const TMKDIR: u8 = 72;
const TRENAMEAT: u8 = 74;
const TUNLINKAT: u8 = 76;
const TVERSION: u8 = 100;
const TAUTH: u8 = 102;
const TATTACH: u8 = 104;
const TFLUSH: u8 = 108;
const TWALK: u8 = 110;
const TREAD: u8 = 116;
const TWRITE: u8 = 118;
const TCLUNK: u8 = 120;
const TREMOVE: u8 = 122;

/// `Tlopen`'s flags that would change a file: the access mode bits, and truncating or creating.
const O_ACCMODE: u32 = 0o3;
const O_WRONLY: u32 = 0o1;
const O_CREAT: u32 = 0o100;
const O_TRUNC: u32 = 0o1000;

/// A qid's type for a directory, and a directory entry's types.
const QID_DIR: u8 = 0x80;
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;

/// The attributes `Rgetattr` gives: every basic one.
const GETATTR_BASIC: u64 = 0x7ff;

/// `Tsetattr`'s mask bits: the size, and the times, which a file that takes writes lets a client
/// set, and which change nothing.
const SETATTR_SIZE: u32 = 0x8;
const SETATTR_TIMES: u32 = 0x10 | 0x20 | 0x40 | 0x80 | 0x100;

/// `Rgetlock`'s answer that nothing holds a lock.
const F_UNLCK: u8 = 2;

/// What `Rstatfs` says the file system is: v9fs's magic number.
const V9FS_MAGIC: u32 = 0x0102_1997;

/// Listen on `address`, on each address its host stands for: `localhost` is 127.0.0.1 and `::1`.
///
/// A machine with no IPv6 can't listen on `::1`, and there `localhost` is 127.0.0.1 alone; any
/// other failure, such as a port in use on either, is [`Error::CouldNotListen`]: as `noos
/// forward` listens.
pub(crate) async fn bind_tcp(address: &TreeAddress) -> Result<Vec<TcpListener>> {
    let mut listeners = Vec::new();
    for (at, addr) in address.socket_addrs().into_iter().enumerate() {
        match TcpListener::bind(addr).await {
            Ok(listener) => listeners.push(listener),
            Err(err)
                if address.is_localhost()
                    && at > 0
                    && !matches!(
                        err.kind(),
                        io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
                    ) => {}
            Err(_) => {
                return Err(Error::CouldNotListen {
                    address: address.clone(),
                });
            }
        }
    }
    Ok(listeners)
}

/// Bind `socket` for clients of this user alone, mode `0600`, clearing whatever a server that was
/// killed left there first: the caller owns the folder it is in, so nothing there is a server.
#[cfg(unix)]
pub(crate) fn bind(socket: &Path) -> Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;

    fs::clear_socket_path(socket)?;
    let listener = UnixListener::bind(socket).map_err(Error::Io)?;
    if let Err(err) = std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)) {
        drop(listener);
        let _ = fs::remove_if_present(socket);
        return Err(Error::Io(err));
    }
    Ok(listener)
}

/// Serve `tree` to every client of `listener`, until the task this returns is stopped, which
/// closes every connection with it and stops every request still running on them.
#[cfg(unix)]
pub(crate) fn serve<T: Tree>(listener: UnixListener, tree: Arc<T>) -> JoinHandle<()> {
    tokio::spawn(accept_all(listener, tree, None))
}

/// [`serve`], on every one of `listeners`, to the clients that attach with `token` alone.
pub(crate) fn serve_tcp<T: Tree>(
    listeners: Vec<TcpListener>,
    tree: Arc<T>,
    token: String,
) -> JoinHandle<()> {
    let token: Arc<str> = token.into();
    tokio::spawn(async move {
        // Stopping this task drops these, which stops each listener's task and its connections.
        let mut accepting = JoinSet::new();
        for listener in listeners {
            accepting.spawn(accept_all(
                listener,
                Arc::clone(&tree),
                Some(Arc::clone(&token)),
            ));
        }
        while accepting.join_next().await.is_some() {}
    })
}

/// A listener a connection is accepted from.
trait Accept: Send + 'static {
    type Stream: AsyncRead + AsyncWrite + Send + 'static;

    fn accept_stream(&self) -> impl Future<Output = io::Result<Self::Stream>> + Send;
}

#[cfg(unix)]
impl Accept for UnixListener {
    type Stream = tokio::net::UnixStream;

    async fn accept_stream(&self) -> io::Result<Self::Stream> {
        self.accept().await.map(|(stream, _addr)| stream)
    }
}

impl Accept for TcpListener {
    type Stream = tokio::net::TcpStream;

    async fn accept_stream(&self) -> io::Result<Self::Stream> {
        let (stream, _addr) = self.accept().await?;
        // A reply is a small write the client waits on.
        let _ = stream.set_nodelay(true);
        Ok(stream)
    }
}

/// Answer every client of `listener`, each attaching with `token` when there is one, until this
/// is dropped, which drops every connection with it.
async fn accept_all<L: Accept, T: Tree>(listener: L, tree: Arc<T>, token: Option<Arc<str>>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept_stream() => match accepted {
                Ok(stream) => {
                    connections.spawn(serve_connection(stream, Arc::clone(&tree), token.clone()));
                }
                // Out of file descriptors, say: the next may work.
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
            },
            Some(_) = connections.join_next(), if !connections.is_empty() => (),
        }
    }
}

/// One fid: the path it names, and what opening it gave, once it is open.
struct Fid<H> {
    path: Vec<String>,
    open: Option<Opened<H>>,
}

impl<H> Clone for Fid<H> {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            open: self.open.clone(),
        }
    }
}

/// What an open fid reads.
enum Opened<H> {
    /// A file's contents, or the errno each read fails with.
    File(std::result::Result<Arc<Vec<u8>>, u32>),
    /// A live file, and what it was opened for.
    Live(Arc<H>, Access),
    /// A directory's entries.
    Dir(Arc<Vec<(String, Kind)>>),
}

impl<H> Clone for Opened<H> {
    fn clone(&self) -> Self {
        match self {
            Opened::File(contents) => Opened::File(contents.clone()),
            Opened::Live(handle, access) => Opened::Live(Arc::clone(handle), *access),
            Opened::Dir(entries) => Opened::Dir(Arc::clone(entries)),
        }
    }
}

type Fids<H> = Arc<Mutex<HashMap<u32, Fid<H>>>>;

/// A task this connection started, stopped when this is dropped: so a connection that is
/// dropped, as every one is when [`serve`]'s task is stopped, leaves none of its requests
/// running, holding the tree.
struct Running(JoinHandle<()>);

impl Running {
    /// Stop the task, and wait until it has.
    async fn stop(mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Answer one client until it hangs up or sends something that isn't 9P. With a `token`, an attach
/// must name it.
async fn serve_connection<S, T>(stream: S, tree: Arc<T>, token: Option<Arc<str>>)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
    T: Tree,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (replies, mut outgoing) = mpsc::channel::<Vec<u8>>(64);

    // One writer, so each reply goes out whole.
    let mut writing = Running(tokio::spawn(async move {
        while let Some(reply) = outgoing.recv().await {
            if writer.write_all(&reply).await.is_err() {
                return;
            }
        }
    }));

    let fids: Fids<T::Handle> = Arc::default();
    let mut msize = 8192;
    let mut running: HashMap<u16, Running> = HashMap::new();

    loop {
        let Ok(message) = read_message(&mut reader, msize.max(MAX_MSIZE)).await else {
            break;
        };
        running.retain(|_, task| !task.0.is_finished());
        let (kind, tag, body) = message;

        match kind {
            TVERSION => {
                // A new session: whatever was running and every fid goes.
                for (_, task) in running.drain() {
                    task.stop().await;
                }
                fids.lock().expect("fids lock").clear();
                let reply = version(&body, &mut msize);
                if replies.send(encode(kind + 1, tag, &reply)).await.is_err() {
                    break;
                }
            }
            TFLUSH => {
                let mut fields = Fields::new(&body);
                if let Ok(old) = fields.u16()
                    && let Some(task) = running.remove(&old)
                {
                    task.stop().await;
                }
                if replies.send(encode(kind + 1, tag, &[])).await.is_err() {
                    break;
                }
            }
            _ => {
                let tree = Arc::clone(&tree);
                let fids = Arc::clone(&fids);
                let replies = replies.clone();
                let token = token.clone();
                let task = Running(tokio::spawn(async move {
                    let session = Session {
                        fids: &fids,
                        token: token.as_deref(),
                        msize,
                    };
                    let reply = match answer(&*tree, session, kind, &body).await {
                        Ok(fields) => encode(kind + 1, tag, &fields),
                        Err(errno) => encode(RLERROR, tag, &errno.to_le_bytes()),
                    };
                    let _ = replies.send(reply).await;
                }));
                // A tag a client reuses while its request still runs is its own mistake: the
                // earlier request keeps running, and only the later can be flushed.
                running.insert(tag, task);
            }
        }
    }

    // The client hung up: what it asked for goes with it, and the replies already made go out.
    drop(running);
    drop(replies);
    let _ = (&mut writing.0).await;
}

/// Read one message: its type, tag and fields. Fails on a message larger than `limit`, or
/// smaller than its header, as well as on a connection that ends.
async fn read_message(
    reader: &mut (impl AsyncReadExt + Unpin),
    limit: u32,
) -> io::Result<(u8, u16, Vec<u8>)> {
    let size = reader.read_u32_le().await?;
    if !(HEADER..=limit).contains(&size) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a message of a size 9P doesn't allow",
        ));
    }
    let kind = reader.read_u8().await?;
    let tag = reader.read_u16_le().await?;
    let mut body = vec![0; (size - HEADER) as usize];
    reader.read_exact(&mut body).await?;
    Ok((kind, tag, body))
}

/// A message of `kind` with `tag` and `fields`, as it goes on the wire.
fn encode(kind: u8, tag: u16, fields: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(HEADER as usize + fields.len());
    let length = u32::try_from(fields.len()).expect("a reply fits in its msize");
    message.extend_from_slice(&(HEADER + length).to_le_bytes());
    message.push(kind);
    message.extend_from_slice(&tag.to_le_bytes());
    message.extend_from_slice(fields);
    message
}

/// `Rversion`'s fields for a `Tversion`'s, agreeing `msize`: 9P2000.L or nothing.
fn version(body: &[u8], msize: &mut u32) -> Vec<u8> {
    let mut fields = Fields::new(body);
    let offered = fields.u32().unwrap_or(0);
    let version = fields.string().unwrap_or_default();

    // `9P2000.L` and anything after it, as 9P has it: a version with more after a dot is that
    // version with extensions this server doesn't know.
    let speaks = version == VERSION || version.starts_with("9P2000.L.");
    *msize = offered.clamp(IO_HEADER + 1, MAX_MSIZE);

    let mut reply = Vec::new();
    put_u32(&mut reply, *msize);
    put_str(&mut reply, if speaks { VERSION } else { UNKNOWN });
    reply
}

/// What a request is answered in: its connection's fids, the token an attach must name, if any,
/// and the message size agreed.
struct Session<'a, H> {
    fids: &'a Fids<H>,
    token: Option<&'a str>,
    msize: u32,
}

/// Whether `given` is `token`, taking as long for every `given` of its length, so the time an
/// attach takes says nothing about how much of a guess was right.
fn is_token(given: &str, token: &str) -> bool {
    given.len() == token.len()
        && given
            .bytes()
            .zip(token.bytes())
            .fold(0, |differ, (a, b)| differ | (a ^ b))
            == 0
}

/// The fields of the reply to a request of `kind` with `body`, or the errno it fails with.
async fn answer<T: Tree>(
    tree: &T,
    session: Session<'_, T::Handle>,
    kind: u8,
    body: &[u8],
) -> std::result::Result<Vec<u8>, u32> {
    let Session { fids, token, msize } = session;
    let mut fields = Fields::new(body);

    // Every request but these names a fid first, which only an attach makes: one that isn't there
    // is `EBADF`, whatever the request, so nothing is served before an attach.
    if !matches!(kind, TATTACH | TAUTH | TVERSION | TFLUSH) {
        let fid = Fields::new(body).u32()?;
        if !fids.lock().expect("fids lock").contains_key(&fid) {
            return Err(EBADF);
        }
    }

    match kind {
        TATTACH => attach(fids, token, &mut fields),
        TWALK => walk(tree, fids, &mut fields),
        TGETATTR => getattr(tree, fids, fields.u32()?).await,
        TLOPEN => {
            let fid = fields.u32()?;
            let flags = fields.u32()?;
            lopen(tree, fids, fid, flags).await
        }
        TREAD => {
            let fid = fields.u32()?;
            let offset = fields.u64()?;
            let count = fields.u32()?.min(msize - IO_HEADER);
            read(tree, fids, fid, offset, count).await
        }
        TWRITE => {
            let fid = fields.u32()?;
            fields.u64()?;
            let count = fields.u32()?;
            let data = fields.take(count as usize)?.to_vec();
            write(tree, fids, fid, data).await
        }
        TSETATTR => {
            let fid = fields.u32()?;
            let valid = fields.u32()?;
            for _ in 0..3 {
                fields.u32()?;
            }
            let size = fields.u64()?;
            setattr(tree, fids, fid, valid, size)
        }
        TREADDIR => {
            let fid = fields.u32()?;
            let offset = fields.u64()?;
            let count = fields.u32()?.min(msize - IO_HEADER);
            readdir(fids, fid, offset, count)
        }
        TCLUNK => match fids.lock().expect("fids lock").remove(&fields.u32()?) {
            Some(_) => Ok(Vec::new()),
            None => Err(EBADF),
        },
        TREMOVE => {
            // A remove lets its fid go whether or not it removes anything, as 9P has it.
            fids.lock().expect("fids lock").remove(&fields.u32()?);
            Err(EACCES)
        }
        TSTATFS => Ok(statfs()),
        TFSYNC => Ok(Vec::new()),
        // Nothing can change, so a lock has nothing to protect, and is always given.
        TLOCK => Ok(vec![0]),
        TGETLOCK => getlock(&mut fields),
        TLCREATE | TSYMLINK | TMKNOD | TRENAME | TXATTRCREATE | TLINK | TMKDIR | TRENAMEAT
        | TUNLINKAT => Err(EACCES),
        TREADLINK => Err(EINVAL),
        // `Tauth` and `Txattrwalk` (30) among them: no authentication, and no extended attributes.
        _ => Err(EOPNOTSUPP),
    }
}

/// `Tattach`: a fid at the tree's root, for the token if the tree has one.
fn attach<H>(
    fids: &Fids<H>,
    token: Option<&str>,
    fields: &mut Fields,
) -> std::result::Result<Vec<u8>, u32> {
    let fid = fields.u32()?;
    let _afid = fields.u32()?;
    let _uname = fields.string()?;
    let aname = fields.string()?;
    if let Some(token) = token
        && !is_token(&aname, token)
    {
        return Err(EACCES);
    }
    fids.lock().expect("fids lock").insert(
        fid,
        Fid {
            path: Vec::new(),
            open: None,
        },
    );
    Ok(qid(&[], Kind::Dir))
}

/// `Tstatfs`: a file system of 4096-byte blocks, none of them free, and names of up to 255
/// bytes.
fn statfs() -> Vec<u8> {
    let mut reply = Vec::new();
    put_u32(&mut reply, V9FS_MAGIC);
    put_u32(&mut reply, 4096);
    for _ in 0..6 {
        put_u64(&mut reply, 0);
    }
    put_u32(&mut reply, 255);
    reply
}

/// `Tgetlock`: the lock asked about, unlocked.
fn getlock(fields: &mut Fields) -> std::result::Result<Vec<u8>, u32> {
    fields.u32()?;
    fields.u8()?;
    let start = fields.u64()?;
    let length = fields.u64()?;
    let proc_id = fields.u32()?;
    let client_id = fields.string()?;
    let mut reply = vec![F_UNLCK];
    put_u64(&mut reply, start);
    put_u64(&mut reply, length);
    put_u32(&mut reply, proc_id);
    put_str(&mut reply, &client_id);
    Ok(reply)
}

/// `Twalk`: walk the names from a fid, as a new fid or the same one.
fn walk<T: Tree>(
    tree: &T,
    fids: &Fids<T::Handle>,
    fields: &mut Fields,
) -> std::result::Result<Vec<u8>, u32> {
    let fid = fields.u32()?;
    let newfid = fields.u32()?;
    let count = usize::from(fields.u16()?);
    if count > MAX_WALK {
        return Err(EINVAL);
    }
    let names = (0..count)
        .map(|_| fields.string())
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let mut path = {
        let fids = fids.lock().expect("fids lock");
        if newfid != fid && fids.contains_key(&newfid) {
            return Err(EBADF);
        }
        fids.get(&fid).ok_or(EBADF)?.path.clone()
    };

    let mut qids = Vec::new();
    for name in &names {
        if tree.kind(&path) != Some(Kind::Dir) {
            break;
        }
        let mut next = path.clone();
        if name == ".." {
            next.pop();
        } else {
            next.push(name.clone());
        }
        let Some(kind) = tree.kind(&next) else {
            break;
        };
        qids.extend_from_slice(&qid(&next, kind));
        path = next;
    }

    let walked = qids.len() / QID_LEN;
    if walked < names.len() {
        // Not even the first name: nothing was walked, and that is the error.
        if walked == 0 {
            return Err(ENOENT);
        }
    } else {
        fids.lock()
            .expect("fids lock")
            .insert(newfid, Fid { path, open: None });
    }

    let mut reply = Vec::new();
    put_u16(&mut reply, u16::try_from(walked).expect("16 names at most"));
    reply.extend_from_slice(&qids);
    Ok(reply)
}

/// `Tgetattr`: what is at a fid's path, now.
async fn getattr<T: Tree>(
    tree: &T,
    fids: &Fids<T::Handle>,
    fid: u32,
) -> std::result::Result<Vec<u8>, u32> {
    let Fid { path, open } = fids
        .lock()
        .expect("fids lock")
        .get(&fid)
        .cloned()
        .ok_or(EBADF)?;
    let kind = tree.kind(&path).ok_or(ENOENT)?;

    let size = match (kind, open) {
        (Kind::Dir, _) => 0,
        (Kind::File, Some(Opened::File(Ok(contents)))) => contents.len() as u64,
        (Kind::File, Some(Opened::Live(handle, _))) => tree.size(&handle),
        (Kind::File, _) => tree.size_of(&path).await.unwrap_or(0),
    };
    let (mode, nlink) = match kind {
        Kind::Dir => (0o040_555, 2),
        Kind::File => (0o100_000 | tree.mode(&path), 1),
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();

    let mut reply = Vec::new();
    put_u64(&mut reply, GETATTR_BASIC);
    reply.extend_from_slice(&qid(&path, kind));
    put_u32(&mut reply, mode);
    let (uid, gid) = owner();
    put_u32(&mut reply, uid);
    put_u32(&mut reply, gid);
    put_u64(&mut reply, nlink);
    put_u64(&mut reply, 0);
    put_u64(&mut reply, size);
    put_u64(&mut reply, 4096);
    put_u64(&mut reply, size.div_ceil(512));
    // Access, modification and change: now, since what a file reads is computed when it is.
    for _ in 0..3 {
        put_u64(&mut reply, now.as_secs());
        put_u64(&mut reply, u64::from(now.subsec_nanos()));
    }
    // Birth, generation and data version: none.
    for _ in 0..4 {
        put_u64(&mut reply, 0);
    }
    Ok(reply)
}

/// The user and group a file is owned by: the server's own on Unix, and none on Windows, which
/// has no such numbers.
#[cfg(unix)]
fn owner() -> (u32, u32) {
    (
        rustix::process::getuid().as_raw(),
        rustix::process::getgid().as_raw(),
    )
}

#[cfg(not(unix))]
fn owner() -> (u32, u32) {
    (0, 0)
}

/// `Tlopen`: open a fid, which computes what a file reads, or opens a live one. A file opens to
/// write, or to truncate, only when its mode says it takes writes, and a directory never does;
/// truncating such a file changes nothing.
async fn lopen<T: Tree>(
    tree: &T,
    fids: &Fids<T::Handle>,
    fid: u32,
    flags: u32,
) -> std::result::Result<Vec<u8>, u32> {
    let path = {
        let fids = fids.lock().expect("fids lock");
        let found = fids.get(&fid).ok_or(EBADF)?;
        if found.open.is_some() {
            return Err(EBADF);
        }
        found.path.clone()
    };
    let kind = tree.kind(&path).ok_or(ENOENT)?;
    let access = Access {
        read: flags & O_ACCMODE != O_WRONLY,
        write: flags & O_ACCMODE != 0,
    };
    let changes = access.write || flags & (O_TRUNC | O_CREAT) != 0;
    let mode = match kind {
        Kind::Dir => 0o555,
        Kind::File => tree.mode(&path),
    };
    if (changes && mode & 0o200 == 0) || (access.read && mode & 0o400 == 0) {
        return Err(EACCES);
    }

    let opened = match kind {
        Kind::Dir => Opened::Dir(Arc::new(tree.list(&path).ok_or(ENOENT)?)),
        Kind::File => match tree.open(&path, access).await.ok_or(ENOENT)? {
            Contents::Fixed(contents) => Opened::File(contents.map(Arc::new)),
            Contents::Live(handle) => Opened::Live(Arc::new(handle), access),
        },
    };

    // A fid let go while it was being opened stays gone.
    let mut fids = fids.lock().expect("fids lock");
    let found = fids.get_mut(&fid).ok_or(EBADF)?;
    found.open = Some(opened);

    let mut reply = qid(&path, kind);
    put_u32(&mut reply, 0);
    Ok(reply)
}

/// What the open `fid` is, if it is open.
fn opened<H>(fids: &Fids<H>, fid: u32) -> std::result::Result<Opened<H>, u32> {
    fids.lock()
        .expect("fids lock")
        .get(&fid)
        .ok_or(EBADF)?
        .open
        .clone()
        .ok_or(EBADF)
}

/// `Tread`: what an open file reads, from `offset`.
async fn read<T: Tree>(
    tree: &T,
    fids: &Fids<T::Handle>,
    fid: u32,
    offset: u64,
    count: u32,
) -> std::result::Result<Vec<u8>, u32> {
    let contents = match opened(fids, fid)? {
        Opened::Dir(_) => return Err(EISDIR),
        Opened::Live(_, access) if !access.read => return Err(EBADF),
        Opened::Live(handle, _) => {
            let mut bytes = tree.read(&handle, offset, count).await?;
            bytes.truncate(count as usize);
            let mut reply = Vec::with_capacity(4 + bytes.len());
            put_u32(
                &mut reply,
                u32::try_from(bytes.len()).expect("`count` bytes at most"),
            );
            reply.extend_from_slice(&bytes);
            return Ok(reply);
        }
        Opened::File(contents) => contents?,
    };

    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(contents.len());
    let end = start.saturating_add(count as usize).min(contents.len());
    let mut reply = Vec::with_capacity(4 + end - start);
    put_u32(
        &mut reply,
        u32::try_from(end - start).expect("`count` bytes at most"),
    );
    reply.extend_from_slice(&contents[start..end]);
    Ok(reply)
}

/// `Twrite`: write to a live file opened to write. Anything else is `EACCES`, as nothing else
/// takes writes.
async fn write<T: Tree>(
    tree: &T,
    fids: &Fids<T::Handle>,
    fid: u32,
    data: Vec<u8>,
) -> std::result::Result<Vec<u8>, u32> {
    let Ok(Opened::Live(handle, access)) = opened(fids, fid) else {
        return Err(EACCES);
    };
    if !access.write {
        return Err(EACCES);
    }
    let count = tree.write(&handle, data).await?;
    let mut reply = Vec::new();
    put_u32(&mut reply, count);
    Ok(reply)
}

/// `Tsetattr`: only a file that takes writes takes one, and only to truncate it to nothing or set
/// its times, which change nothing: what a shell's `>` does before it writes.
fn setattr<T: Tree>(
    tree: &T,
    fids: &Fids<T::Handle>,
    fid: u32,
    valid: u32,
    size: u64,
) -> std::result::Result<Vec<u8>, u32> {
    let path = fids
        .lock()
        .expect("fids lock")
        .get(&fid)
        .ok_or(EBADF)?
        .path
        .clone();
    let writable = tree.kind(&path) == Some(Kind::File) && tree.mode(&path) & 0o200 != 0;
    let harmless =
        valid & !(SETATTR_SIZE | SETATTR_TIMES) == 0 && (valid & SETATTR_SIZE == 0 || size == 0);
    if writable && harmless {
        Ok(Vec::new())
    } else {
        Err(EACCES)
    }
}

/// `Treaddir`: the entries of an open directory, from the one after `offset`, as many as fit.
fn readdir<H>(
    fids: &Fids<H>,
    fid: u32,
    offset: u64,
    count: u32,
) -> std::result::Result<Vec<u8>, u32> {
    let fid = fids
        .lock()
        .expect("fids lock")
        .get(&fid)
        .cloned()
        .ok_or(EBADF)?;
    let entries = match fid.open.ok_or(EBADF)? {
        Opened::File(_) | Opened::Live(..) => return Err(ENOTDIR),
        Opened::Dir(entries) => entries,
    };

    let mut data = Vec::new();
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    for (at, (name, kind)) in entries.iter().enumerate().skip(start) {
        let mut path = fid.path.clone();
        path.push(name.clone());

        let mut entry = qid(&path, *kind);
        // The offset of the entry after this one, which is where the next read starts.
        put_u64(&mut entry, at as u64 + 1);
        entry.push(match kind {
            Kind::Dir => DT_DIR,
            Kind::File => DT_REG,
        });
        put_str(&mut entry, name);

        if data.len() + entry.len() > count as usize {
            break;
        }
        data.extend_from_slice(&entry);
    }

    let mut reply = Vec::with_capacity(4 + data.len());
    put_u32(
        &mut reply,
        u32::try_from(data.len()).expect("`count` bytes at most"),
    );
    reply.extend_from_slice(&data);
    Ok(reply)
}

/// The length of a qid: type, version and path.
const QID_LEN: usize = 13;

/// The qid of what is at `path`: its type, version 0, and a number from its path, the same
/// for the same path every time.
fn qid(path: &[String], kind: Kind) -> Vec<u8> {
    let mut qid = Vec::with_capacity(QID_LEN);
    qid.push(match kind {
        Kind::Dir => QID_DIR,
        Kind::File => 0,
    });
    put_u32(&mut qid, 0);
    // FNV-1a over the path's names, each followed by a `/`.
    let number = path
        .iter()
        .flat_map(|name| name.bytes().chain(std::iter::once(b'/')))
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    put_u64(&mut qid, number);
    qid
}

/// A message's fields, read in order. A message shorter than its fields is `EINVAL`.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn new(body: &'a [u8]) -> Self {
        Fields(body)
    }

    fn take(&mut self, len: usize) -> std::result::Result<&'a [u8], u32> {
        if len > self.0.len() {
            return Err(EINVAL);
        }
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(taken)
    }

    fn u8(&mut self) -> std::result::Result<u8, u32> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> std::result::Result<u16, u32> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("2 bytes"),
        ))
    }

    fn u32(&mut self) -> std::result::Result<u32, u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    fn u64(&mut self) -> std::result::Result<u64, u32> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    fn string(&mut self) -> std::result::Result<String, u32> {
        let len = usize::from(self.u16()?);
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| EINVAL)
    }
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, text: &str) {
    put_u16(out, u16::try_from(text.len()).expect("a name under 64 KiB"));
    out.extend_from_slice(text.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A root with one file, `slow`, whose open never finishes, and `fast`, which reads `hi`.
    struct Slow;

    impl Tree for Slow {
        type Handle = ();

        fn kind(&self, path: &[String]) -> Option<Kind> {
            match path {
                [] => Some(Kind::Dir),
                [name] if name == "slow" || name == "fast" => Some(Kind::File),
                _ => None,
            }
        }

        fn list(&self, path: &[String]) -> Option<Vec<(String, Kind)>> {
            path.is_empty().then(|| {
                vec![
                    ("fast".to_owned(), Kind::File),
                    ("slow".to_owned(), Kind::File),
                ]
            })
        }

        async fn open(&self, path: &[String], _access: Access) -> Option<Contents<()>> {
            if path == ["slow"] {
                std::future::pending::<()>().await;
            }
            Some(Contents::Fixed(Ok(b"hi".to_vec())))
        }

        fn peek(&self, _path: &[String]) -> impl Future<Output = Option<Vec<u8>>> + Send {
            std::future::ready(Some(b"hi".to_vec()))
        }
    }

    /// Send a message of `kind` with `tag` and `fields`.
    async fn send(stream: &mut (impl AsyncWrite + Unpin), kind: u8, tag: u16, fields: Vec<u8>) {
        stream.write_all(&encode(kind, tag, &fields)).await.unwrap();
    }

    /// The next message: its type, tag and fields.
    async fn next(stream: &mut (impl AsyncRead + Unpin)) -> (u8, u16, Vec<u8>) {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            read_message(stream, MAX_MSIZE),
        )
        .await
        .expect("a reply in time")
        .unwrap()
    }

    fn walk_fields(fid: u32, newfid: u32, names: &[&str]) -> Vec<u8> {
        let mut fields = Vec::new();
        put_u32(&mut fields, fid);
        put_u32(&mut fields, newfid);
        put_u16(
            &mut fields,
            u16::try_from(names.len()).expect("a few names"),
        );
        for name in names {
            put_str(&mut fields, name);
        }
        fields
    }

    /// A connection to [`Slow`], versioned and attached as fid 0.
    async fn attached() -> tokio::io::DuplexStream {
        let (client, server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(serve_connection(server, Arc::new(Slow), None));
        handshake(client).await
    }

    /// `client`, versioned and attached as fid 0.
    async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(mut client: S) -> S {
        versioned(&mut client).await;
        let (kind, _, _) = attach(&mut client, "").await;
        assert_eq!(kind, TATTACH + 1);
        client
    }

    /// Agree on 9P2000.L on `client`.
    async fn versioned(client: &mut (impl AsyncRead + AsyncWrite + Unpin)) {
        let mut fields = Vec::new();
        put_u32(&mut fields, 8192);
        put_str(&mut fields, VERSION);
        send(client, TVERSION, u16::MAX, fields).await;
        assert_eq!(next(client).await.0, TVERSION + 1);
    }

    /// Attach fid 0 with the attach name `aname`, and the reply.
    async fn attach(
        client: &mut (impl AsyncRead + AsyncWrite + Unpin),
        aname: &str,
    ) -> (u8, u16, Vec<u8>) {
        let mut fields = Vec::new();
        put_u32(&mut fields, 0);
        put_u32(&mut fields, u32::MAX);
        put_str(&mut fields, "");
        put_str(&mut fields, aname);
        put_u32(&mut fields, u32::MAX);
        send(client, TATTACH, 1, fields).await;
        next(client).await
    }

    /// On TCP, an attach must name the token: any other fails with `EACCES`, and makes no fid,
    /// so every request after it that names one is `EBADF`.
    #[tokio::test]
    async fn an_attach_on_tcp_must_name_the_token() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = serve_tcp(vec![listener], Arc::new(Slow), "secret".to_owned());
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        versioned(&mut client).await;

        for aname in ["", "secreT", "secret\n", "secre", "secrets"] {
            let (kind, _, fields) = attach(&mut client, aname).await;
            assert_eq!(
                (kind, fields),
                (RLERROR, EACCES.to_le_bytes().to_vec()),
                "{aname:?}"
            );
            for kind in [TSTATFS, TGETATTR, TCLUNK, TFSYNC] {
                send(&mut client, kind, 2, 0u32.to_le_bytes().to_vec()).await;
                let (got, _, fields) = next(&mut client).await;
                assert_eq!((got, fields), (RLERROR, EBADF.to_le_bytes().to_vec()));
            }
            send(&mut client, TWALK, 3, walk_fields(0, 1, &["fast"])).await;
            let (got, _, fields) = next(&mut client).await;
            assert_eq!((got, fields), (RLERROR, EBADF.to_le_bytes().to_vec()));
        }

        assert_eq!(attach(&mut client, "secret").await.0, TATTACH + 1);
        send(&mut client, TWALK, 3, walk_fields(0, 1, &["fast"])).await;
        assert_eq!(next(&mut client).await.0, TWALK + 1);
        server.abort();
    }

    /// Whether an attach name is the token compares every byte, and the length.
    #[test]
    fn a_token_is_the_same_bytes_alone() {
        assert!(is_token("0a1b", "0a1b"));
        for other in ["", "0a1", "0a1b2", "0A1B", "0a1c"] {
            assert!(!is_token(other, "0a1b"), "{other:?}");
        }
    }

    /// A flushed request is never answered: the `Rflush` comes, and nothing for the request after
    /// it, so a client can use its tag again.
    #[tokio::test]
    async fn a_flushed_request_is_never_answered() {
        let mut client = attached().await;
        send(&mut client, TWALK, 2, walk_fields(0, 1, &["slow"])).await;
        assert_eq!(next(&mut client).await.0, TWALK + 1);

        let mut fields = Vec::new();
        put_u32(&mut fields, 1);
        put_u32(&mut fields, 0);
        send(&mut client, TLOPEN, 5, fields).await;
        send(&mut client, TFLUSH, 6, 5u16.to_le_bytes().to_vec()).await;
        let (kind, tag, _) = next(&mut client).await;
        assert_eq!((kind, tag), (TFLUSH + 1, 6));

        // The fid is still there, unopened, and the next answer is to the next request.
        send(&mut client, TCLUNK, 5, 1u32.to_le_bytes().to_vec()).await;
        let (kind, tag, _) = next(&mut client).await;
        assert_eq!((kind, tag), (TCLUNK + 1, 5));
    }

    /// A walk that stops part of the way answers with the names it walked, and makes no fid; one
    /// whose first name isn't there is `ENOENT`.
    #[tokio::test]
    async fn a_walk_part_of_the_way_makes_no_fid() {
        let mut client = attached().await;

        send(&mut client, TWALK, 2, walk_fields(0, 1, &["fast", "nope"])).await;
        let (kind, _, fields) = next(&mut client).await;
        assert_eq!(kind, TWALK + 1);
        assert_eq!(u16::from_le_bytes([fields[0], fields[1]]), 1);

        send(&mut client, TCLUNK, 3, 1u32.to_le_bytes().to_vec()).await;
        let (kind, _, fields) = next(&mut client).await;
        assert_eq!((kind, fields), (RLERROR, EBADF.to_le_bytes().to_vec()));

        send(&mut client, TWALK, 4, walk_fields(0, 1, &["nope"])).await;
        let (kind, _, fields) = next(&mut client).await;
        assert_eq!((kind, fields), (RLERROR, ENOENT.to_le_bytes().to_vec()));
    }

    /// Stopping the server while a request is still running, as a node that stops does during a
    /// slow open, stops that request too: nothing is left holding the tree.
    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_the_server_stops_its_running_requests() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("noos.9p");
        let tree = Arc::new(Slow);
        let server = serve(bind(&socket).unwrap(), Arc::clone(&tree));

        let mut client = handshake(tokio::net::UnixStream::connect(&socket).await.unwrap()).await;
        send(&mut client, TWALK, 2, walk_fields(0, 1, &["slow"])).await;
        assert_eq!(next(&mut client).await.0, TWALK + 1);
        let mut fields = Vec::new();
        put_u32(&mut fields, 1);
        put_u32(&mut fields, 0);
        send(&mut client, TLOPEN, 3, fields).await;

        // The open is running once it holds the tree.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while Arc::strong_count(&tree) < 4 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the open never started"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        server.abort();
        let _ = server.await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while Arc::strong_count(&tree) > 1 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "a request still holds the tree after the server stopped"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}
