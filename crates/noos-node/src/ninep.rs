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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Dir,
    File,
}

pub(crate) trait Tree: Send + Sync + 'static {
    type Handle: Send + Sync + 'static;

    fn kind(&self, path: &[String]) -> Option<Kind>;

    fn mode(&self, _path: &[String]) -> u32 {
        0o444
    }

    fn list(&self, path: &[String]) -> Option<Vec<(String, Kind)>>;

    fn open(
        &self,
        path: &[String],
        access: Access,
    ) -> impl Future<Output = Option<Contents<Self::Handle>>> + Send;

    fn peek(&self, path: &[String]) -> impl Future<Output = Option<Vec<u8>>> + Send;

    fn size_of(&self, path: &[String]) -> impl Future<Output = Option<u64>> + Send {
        async move { self.peek(path).await.map(|contents| contents.len() as u64) }
    }

    fn read(
        &self,
        _handle: &Self::Handle,
        _offset: u64,
        _count: u32,
    ) -> impl Future<Output = std::result::Result<Vec<u8>, u32>> + Send {
        std::future::ready(Ok(Vec::new()))
    }

    fn write(
        &self,
        _handle: &Self::Handle,
        _data: Vec<u8>,
    ) -> impl Future<Output = std::result::Result<u32, u32>> + Send {
        std::future::ready(Err(EACCES))
    }

    fn size(&self, _handle: &Self::Handle) -> u64 {
        0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Access {
    pub(crate) read: bool,
    pub(crate) write: bool,
}

pub(crate) enum Contents<H> {
    Fixed(std::result::Result<Vec<u8>, u32>),
    Live(H),
}

const MAX_MSIZE: u32 = 128 * 1024;

const HEADER: u32 = 7;

const IO_HEADER: u32 = HEADER + 4;

const VERSION: &str = "9P2000.L";
const UNKNOWN: &str = "unknown";

const MAX_WALK: usize = 16;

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

const O_ACCMODE: u32 = 0o3;
const O_WRONLY: u32 = 0o1;
const O_CREAT: u32 = 0o100;
const O_TRUNC: u32 = 0o1000;

const QID_DIR: u8 = 0x80;
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;

const GETATTR_BASIC: u64 = 0x7ff;

const SETATTR_SIZE: u32 = 0x8;
const SETATTR_TIMES: u32 = 0x10 | 0x20 | 0x40 | 0x80 | 0x100;

const F_UNLCK: u8 = 2;

const V9FS_MAGIC: u32 = 0x0102_1997;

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

#[cfg(unix)]
pub(crate) fn serve<T: Tree>(listener: UnixListener, tree: Arc<T>) -> JoinHandle<()> {
    tokio::spawn(accept_all(listener, tree, None))
}

pub(crate) fn serve_tcp<T: Tree>(
    listeners: Vec<TcpListener>,
    tree: Arc<T>,
    token: String,
) -> JoinHandle<()> {
    let token: Arc<str> = token.into();
    tokio::spawn(async move {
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
        let _ = stream.set_nodelay(true);
        Ok(stream)
    }
}

async fn accept_all<L: Accept, T: Tree>(listener: L, tree: Arc<T>, token: Option<Arc<str>>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept_stream() => match accepted {
                Ok(stream) => {
                    connections.spawn(serve_connection(stream, Arc::clone(&tree), token.clone()));
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
            },
            Some(_) = connections.join_next(), if !connections.is_empty() => (),
        }
    }
}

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

enum Opened<H> {
    File(std::result::Result<Arc<Vec<u8>>, u32>),
    Live(Arc<H>, Access),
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

struct Running(JoinHandle<()>);

impl Running {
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

async fn serve_connection<S, T>(stream: S, tree: Arc<T>, token: Option<Arc<str>>)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
    T: Tree,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (replies, mut outgoing) = mpsc::channel::<Vec<u8>>(64);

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
                running.insert(tag, task);
            }
        }
    }

    drop(running);
    drop(replies);
    let _ = (&mut writing.0).await;
}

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

fn encode(kind: u8, tag: u16, fields: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(HEADER as usize + fields.len());
    let length = u32::try_from(fields.len()).expect("a reply fits in its msize");
    message.extend_from_slice(&(HEADER + length).to_le_bytes());
    message.push(kind);
    message.extend_from_slice(&tag.to_le_bytes());
    message.extend_from_slice(fields);
    message
}

fn version(body: &[u8], msize: &mut u32) -> Vec<u8> {
    let mut fields = Fields::new(body);
    let offered = fields.u32().unwrap_or(0);
    let version = fields.string().unwrap_or_default();

    let speaks = version == VERSION || version.starts_with("9P2000.L.");
    *msize = offered.clamp(IO_HEADER + 1, MAX_MSIZE);

    let mut reply = Vec::new();
    put_u32(&mut reply, *msize);
    put_str(&mut reply, if speaks { VERSION } else { UNKNOWN });
    reply
}

struct Session<'a, H> {
    fids: &'a Fids<H>,
    token: Option<&'a str>,
    msize: u32,
}

fn is_token(given: &str, token: &str) -> bool {
    given.len() == token.len()
        && given
            .bytes()
            .zip(token.bytes())
            .fold(0, |differ, (a, b)| differ | (a ^ b))
            == 0
}

async fn answer<T: Tree>(
    tree: &T,
    session: Session<'_, T::Handle>,
    kind: u8,
    body: &[u8],
) -> std::result::Result<Vec<u8>, u32> {
    let Session { fids, token, msize } = session;
    let mut fields = Fields::new(body);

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
            fids.lock().expect("fids lock").remove(&fields.u32()?);
            Err(EACCES)
        }
        TSTATFS => Ok(statfs()),
        TFSYNC => Ok(Vec::new()),
        TLOCK => Ok(vec![0]),
        TGETLOCK => getlock(&mut fields),
        TLCREATE | TSYMLINK | TMKNOD | TRENAME | TXATTRCREATE | TLINK | TMKDIR | TRENAMEAT
        | TUNLINKAT => Err(EACCES),
        TREADLINK => Err(EINVAL),
        _ => Err(EOPNOTSUPP),
    }
}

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
    for _ in 0..3 {
        put_u64(&mut reply, now.as_secs());
        put_u64(&mut reply, u64::from(now.subsec_nanos()));
    }
    for _ in 0..4 {
        put_u64(&mut reply, 0);
    }
    Ok(reply)
}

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

    let mut fids = fids.lock().expect("fids lock");
    let found = fids.get_mut(&fid).ok_or(EBADF)?;
    found.open = Some(opened);

    let mut reply = qid(&path, kind);
    put_u32(&mut reply, 0);
    Ok(reply)
}

fn opened<H>(fids: &Fids<H>, fid: u32) -> std::result::Result<Opened<H>, u32> {
    fids.lock()
        .expect("fids lock")
        .get(&fid)
        .ok_or(EBADF)?
        .open
        .clone()
        .ok_or(EBADF)
}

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

const QID_LEN: usize = 13;

fn qid(path: &[String], kind: Kind) -> Vec<u8> {
    let mut qid = Vec::with_capacity(QID_LEN);
    qid.push(match kind {
        Kind::Dir => QID_DIR,
        Kind::File => 0,
    });
    put_u32(&mut qid, 0);
    let number = path
        .iter()
        .flat_map(|name| name.bytes().chain(std::iter::once(b'/')))
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    put_u64(&mut qid, number);
    qid
}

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

    async fn send(stream: &mut (impl AsyncWrite + Unpin), kind: u8, tag: u16, fields: Vec<u8>) {
        stream.write_all(&encode(kind, tag, &fields)).await.unwrap();
    }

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

    async fn attached() -> tokio::io::DuplexStream {
        let (client, server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(serve_connection(server, Arc::new(Slow), None));
        handshake(client).await
    }

    async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(mut client: S) -> S {
        versioned(&mut client).await;
        let (kind, _, _) = attach(&mut client, "").await;
        assert_eq!(kind, TATTACH + 1);
        client
    }

    async fn versioned(client: &mut (impl AsyncRead + AsyncWrite + Unpin)) {
        let mut fields = Vec::new();
        put_u32(&mut fields, 8192);
        put_str(&mut fields, VERSION);
        send(client, TVERSION, u16::MAX, fields).await;
        assert_eq!(next(client).await.0, TVERSION + 1);
    }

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

    #[test]
    fn a_token_is_the_same_bytes_alone() {
        assert!(is_token("0a1b", "0a1b"));
        for other in ["", "0a1", "0a1b2", "0A1B", "0a1c"] {
            assert!(!is_token(other, "0a1b"), "{other:?}");
        }
    }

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

        send(&mut client, TCLUNK, 5, 1u32.to_le_bytes().to_vec()).await;
        let (kind, tag, _) = next(&mut client).await;
        assert_eq!((kind, tag), (TCLUNK + 1, 5));
    }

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
