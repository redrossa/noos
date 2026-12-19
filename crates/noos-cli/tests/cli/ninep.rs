//! A small 9P2000.L client, blocking, over a Unix socket or a TCP address: what the tests read a
//! node's file tree with, and what `noos-test-9p` is built from.
//!
//! 9P is a request and reply protocol for files. Each message is its size in 4 bytes, its type in
//! one, a tag that pairs a reply with its request in two, then its fields, all little-endian. A
//! client names a file by a fid, a number it picks: `attach` gives the root a fid, `walk` gives a
//! path below a fid a new one, `lopen` opens it, `read` and `readdir` read it, and `clunk` lets
//! the fid go. A failure is an `Rlerror` carrying a Linux errno, whatever system the server is on.
//!
//! One request is in flight at a time, so every tag is the same.

#![allow(dead_code)]

use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};
#[cfg(unix)]
use std::{os::unix::net::UnixStream, path::Path};

/// The errnos a 9P2000.L server answers with: Linux's numbers, on every platform.
pub const ENOENT: u32 = 2;
pub const EIO: u32 = 5;
pub const EBADF: u32 = 9;
pub const EACCES: u32 = 13;
pub const ENOTDIR: u32 = 20;
pub const EISDIR: u32 = 21;
pub const EINVAL: u32 = 22;
pub const ENOSPC: u32 = 28;
pub const EPIPE: u32 = 32;
pub const EHOSTUNREACH: u32 = 113;

/// `lopen`'s and `lcreate`'s flags, as 9P2000.L gives them.
pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_TRUNC: u32 = 0o1000;

/// What a request failed with.
#[derive(Debug)]
pub enum Error {
    /// The server answered `Rlerror` with this errno.
    Errno(u32),
    /// The connection failed, or the server answered something that isn't 9P2000.L.
    Io(io::Error),
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Error::Io(err)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Errno(errno) => write!(f, "errno {errno}"),
            Error::Io(err) => err.fmt(f),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// What `getattr` says about a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    /// The qid's type: `0x80` for a directory, `0` for a file.
    pub qid_type: u8,
    /// The mode, file type included.
    pub mode: u32,
    pub uid: u32,
    pub size: u64,
}

impl Attr {
    pub fn is_dir(&self) -> bool {
        self.qid_type & QID_DIR != 0
    }
}

const QID_DIR: u8 = 0x80;
const NOFID: u32 = u32::MAX;
const TAG: u16 = 1;

const RLERROR: u8 = 7;
const TSTATFS: u8 = 8;
const TLOPEN: u8 = 12;
const TLCREATE: u8 = 14;
const TGETATTR: u8 = 24;
const TSETATTR: u8 = 26;
const TREADDIR: u8 = 40;
const TMKDIR: u8 = 72;
const TRENAMEAT: u8 = 74;
const TUNLINKAT: u8 = 76;
const TVERSION: u8 = 100;
const TATTACH: u8 = 104;
const TWALK: u8 = 110;
const TREAD: u8 = 116;
const TWRITE: u8 = 118;
const TCLUNK: u8 = 120;

/// The fid the root is attached as.
const ROOT: u32 = 0;

/// How long a reply may take before the client gives up.
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// What a client talks over: a Unix socket or a TCP connection.
trait Stream: Read + Write + Send {}

impl<T: Read + Write + Send> Stream for T {}

/// A connection to a 9P2000.L server.
pub struct Client {
    stream: Box<dyn Stream>,
    msize: u32,
    version: String,
    next_fid: u32,
}

impl Client {
    /// Connect to the server on `socket`, agree on 9P2000.L, and attach to its root.
    #[cfg(unix)]
    pub fn connect(socket: &Path) -> Result<Client> {
        Self::connect_as(socket, "9P2000.L")
    }

    /// Connect, and offer `version` rather than 9P2000.L. A server that doesn't speak it answers
    /// `unknown`, and nothing is attached then.
    #[cfg(unix)]
    pub fn connect_as(socket: &Path, version: &str) -> Result<Client> {
        let stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
        let mut client = Self::versioned(Box::new(stream), version)?;
        if client.version == "9P2000.L" {
            client.attach("")?;
        }
        Ok(client)
    }

    /// Connect to the server on the TCP address `address`, agree on 9P2000.L, and attach to its
    /// root with the attach name `aname`.
    pub fn connect_tcp(address: SocketAddr, aname: &str) -> Result<Client> {
        let mut client = Self::open_tcp(address)?;
        client.attach(aname)?;
        Ok(client)
    }

    /// Connect to the server on the TCP address `address` and agree on 9P2000.L, attaching
    /// nothing yet.
    pub fn open_tcp(address: SocketAddr) -> Result<Client> {
        let stream = TcpStream::connect_timeout(&address, REPLY_TIMEOUT)?;
        stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
        stream.set_nodelay(true)?;
        Self::versioned(Box::new(stream), "9P2000.L")
    }

    /// A client on `stream`, once it offered `version` and read what the server agreed on.
    fn versioned(stream: Box<dyn Stream>, version: &str) -> Result<Client> {
        let mut client = Client {
            stream,
            msize: 64 * 1024,
            version: String::new(),
            next_fid: ROOT + 1,
        };

        let mut body = Vec::new();
        put_u32(&mut body, client.msize);
        put_str(&mut body, version);
        let mut reply = client.request_tagged(TVERSION, u16::MAX, &body)?;
        client.msize = reply.u32()?.min(client.msize);
        client.version = reply.string()?;
        Ok(client)
    }

    /// Attach the root as its fid, with the attach name `aname`.
    pub fn attach(&mut self, aname: &str) -> Result<()> {
        let mut body = Vec::new();
        put_u32(&mut body, ROOT);
        put_u32(&mut body, NOFID);
        put_str(&mut body, "");
        put_str(&mut body, aname);
        put_u32(&mut body, NOFID);
        self.request(TATTACH, &body).map(drop)
    }

    /// What `statfs` says about the file system `fid` is in: its type, v9fs's magic number.
    pub fn statfs_fid(&mut self, fid: u32) -> Result<u32> {
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        let mut reply = self.request(TSTATFS, &body)?;
        reply.u32()
    }

    /// The fid the root is attached as.
    pub fn root() -> u32 {
        ROOT
    }

    /// The version the server agreed on.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Walk from the root to `path`, `a/b/c` or empty for the root, as a new fid: a name at a
    /// time, as Linux walks, so a name that isn't there is the server's own `Rlerror`.
    pub fn walk(&mut self, path: &str) -> Result<u32> {
        let fid = self.next_fid;
        self.next_fid += 1;
        self.walk_names(ROOT, fid, &[])?;

        for name in path.split('/').filter(|name| !name.is_empty()) {
            if let Err(err) = self.walk_names(fid, fid, &[name]) {
                let _ = self.clunk(fid);
                return Err(err);
            }
        }
        Ok(fid)
    }

    /// Walk `names` from `fid` as `newfid`. Part of the way is no walk at all here: the server
    /// answers that with fewer qids, and an error only when the first name isn't there.
    pub fn walk_names(&mut self, fid: u32, newfid: u32, names: &[&str]) -> Result<u16> {
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        put_u32(&mut body, newfid);
        put_u16(
            &mut body,
            u16::try_from(names.len()).expect("a length that fits"),
        );
        for name in names {
            put_str(&mut body, name);
        }
        let mut reply = self.request(TWALK, &body)?;
        reply.u16()
    }

    /// Open `fid` with `flags`.
    pub fn lopen(&mut self, fid: u32, flags: u32) -> Result<()> {
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        put_u32(&mut body, flags);
        self.request(TLOPEN, &body).map(drop)
    }

    /// Walk to `path` and open it with `flags`, as a new fid; nothing is left on a failure.
    pub fn open(&mut self, path: &str, flags: u32) -> Result<u32> {
        let fid = self.walk(path)?;
        if let Err(err) = self.lopen(fid, flags) {
            let _ = self.clunk(fid);
            return Err(err);
        }
        Ok(fid)
    }

    /// One read of the open `fid`: at most `count` bytes from `offset`, as one `Tread` gives them.
    pub fn read_at(&mut self, fid: u32, offset: u64, count: u32) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        put_u64(&mut body, offset);
        put_u32(&mut body, count.min(self.msize - 24));
        let mut reply = self.request(TREAD, &body)?;
        let count = reply.u32()? as usize;
        Ok(reply.bytes(count)?.to_vec())
    }

    /// Read all of the open `fid`, from the start, a message at a time.
    pub fn read_fid(&mut self, fid: u32) -> Result<Vec<u8>> {
        let mut contents = Vec::new();
        loop {
            let mut body = Vec::new();
            put_u32(&mut body, fid);
            put_u64(&mut body, contents.len() as u64);
            put_u32(&mut body, self.msize - 24);
            let mut reply = self.request(TREAD, &body)?;
            let count = reply.u32()? as usize;
            if count == 0 {
                return Ok(contents);
            }
            contents.extend_from_slice(reply.bytes(count)?);
        }
    }

    /// The names in the open directory `fid`, in the order the server gives them.
    pub fn readdir_fid(&mut self, fid: u32) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let mut offset = 0;
        loop {
            let mut body = Vec::new();
            put_u32(&mut body, fid);
            put_u64(&mut body, offset);
            put_u32(&mut body, self.msize - 24);
            let mut reply = self.request(TREADDIR, &body)?;
            let count = reply.u32()? as usize;
            if count == 0 {
                return Ok(names);
            }
            let mut entries = Reader(reply.bytes(count)?.to_vec(), 0);
            while entries.1 < entries.0.len() {
                entries.bytes(13)?;
                offset = entries.u64()?;
                entries.u8()?;
                names.push(entries.string()?);
            }
        }
    }

    /// Write `bytes` at the start of the open `fid`, and the count the server took.
    pub fn write_fid(&mut self, fid: u32, bytes: &[u8]) -> Result<u32> {
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        put_u64(&mut body, 0);
        put_u32(
            &mut body,
            u32::try_from(bytes.len()).expect("a length that fits"),
        );
        body.extend_from_slice(bytes);
        let mut reply = self.request(TWRITE, &body)?;
        reply.u32()
    }

    /// What `getattr` says about `fid`.
    pub fn getattr_fid(&mut self, fid: u32) -> Result<Attr> {
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        put_u64(&mut body, 0x7ff);
        let mut reply = self.request(TGETATTR, &body)?;
        reply.u64()?;
        let qid_type = reply.u8()?;
        reply.bytes(12)?;
        let mode = reply.u32()?;
        let uid = reply.u32()?;
        reply.u32()?;
        reply.u64()?;
        reply.u64()?;
        let size = reply.u64()?;
        Ok(Attr {
            qid_type,
            mode,
            uid,
            size,
        })
    }

    /// Let `fid` go.
    pub fn clunk(&mut self, fid: u32) -> Result<()> {
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        self.request(TCLUNK, &body).map(drop)
    }

    /// The contents of the file at `path`: walked to, opened to read, read, and let go.
    pub fn read(&mut self, path: &str) -> Result<Vec<u8>> {
        let fid = self.walk(path)?;
        let read = self.lopen(fid, O_RDONLY).and_then(|()| self.read_fid(fid));
        self.clunk(fid)?;
        read
    }

    /// [`read`](Self::read), as text.
    pub fn read_text(&mut self, path: &str) -> Result<String> {
        let bytes = self.read(path)?;
        String::from_utf8(bytes)
            .map_err(|err| Error::Io(io::Error::new(io::ErrorKind::InvalidData, err)))
    }

    /// The names in the directory at `path`, in the order the server gives them.
    pub fn list(&mut self, path: &str) -> Result<Vec<String>> {
        let fid = self.walk(path)?;
        let listed = self
            .lopen(fid, O_RDONLY)
            .and_then(|()| self.readdir_fid(fid));
        self.clunk(fid)?;
        listed
    }

    /// What `getattr` says about `path`.
    pub fn getattr(&mut self, path: &str) -> Result<Attr> {
        let fid = self.walk(path)?;
        let attr = self.getattr_fid(fid);
        self.clunk(fid)?;
        attr
    }

    /// Create `name` in the directory `dir`, as `lcreate` asks.
    pub fn lcreate(&mut self, dir: &str, name: &str) -> Result<()> {
        let fid = self.walk(dir)?;
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        put_str(&mut body, name);
        put_u32(&mut body, O_WRONLY);
        put_u32(&mut body, 0o644);
        put_u32(&mut body, 0);
        let created = self.request(TLCREATE, &body).map(drop);
        self.clunk(fid)?;
        created
    }

    /// Make the directory `name` in `dir`, as `mkdir` asks.
    pub fn mkdir(&mut self, dir: &str, name: &str) -> Result<()> {
        let fid = self.walk(dir)?;
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        put_str(&mut body, name);
        put_u32(&mut body, 0o755);
        put_u32(&mut body, 0);
        let made = self.request(TMKDIR, &body).map(drop);
        self.clunk(fid)?;
        made
    }

    /// Remove `name` from `dir`, as `unlinkat` asks.
    pub fn unlinkat(&mut self, dir: &str, name: &str) -> Result<()> {
        let fid = self.walk(dir)?;
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        put_str(&mut body, name);
        put_u32(&mut body, 0);
        let removed = self.request(TUNLINKAT, &body).map(drop);
        self.clunk(fid)?;
        removed
    }

    /// Rename `name` in `dir` to `to` in the same directory, as `renameat` asks.
    pub fn renameat(&mut self, dir: &str, name: &str, to: &str) -> Result<()> {
        let fid = self.walk(dir)?;
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        put_str(&mut body, name);
        put_u32(&mut body, fid);
        put_str(&mut body, to);
        let renamed = self.request(TRENAMEAT, &body).map(drop);
        self.clunk(fid)?;
        renamed
    }

    /// Truncate `path` to `size`, as `setattr` asks.
    pub fn truncate(&mut self, path: &str, size: u64) -> Result<()> {
        let fid = self.walk(path)?;
        let mut body = Vec::new();
        put_u32(&mut body, fid);
        // Size only.
        put_u32(&mut body, 0x8);
        put_u32(&mut body, 0);
        put_u32(&mut body, 0);
        put_u32(&mut body, 0);
        put_u64(&mut body, size);
        for _ in 0..4 {
            put_u64(&mut body, 0);
        }
        let truncated = self.request(TSETATTR, &body).map(drop);
        self.clunk(fid)?;
        truncated
    }

    fn request(&mut self, kind: u8, body: &[u8]) -> Result<Reader> {
        self.request_tagged(kind, TAG, body)
    }

    /// Send a `kind` message with `tag` and `body`, and read its reply: its body, or the errno of
    /// an `Rlerror`.
    fn request_tagged(&mut self, kind: u8, tag: u16, body: &[u8]) -> Result<Reader> {
        let mut message = Vec::with_capacity(7 + body.len());
        put_u32(
            &mut message,
            u32::try_from(7 + body.len()).expect("a message that fits"),
        );
        message.push(kind);
        put_u16(&mut message, tag);
        message.extend_from_slice(body);
        self.stream.write_all(&message)?;

        let mut size = [0; 4];
        self.stream.read_exact(&mut size)?;
        let size = u32::from_le_bytes(size) as usize;
        if size < 7 {
            return Err(invalid("a message shorter than its header"));
        }
        let mut reply = vec![0; size - 4];
        self.stream.read_exact(&mut reply)?;

        let mut reader = Reader(reply, 0);
        let got = reader.u8()?;
        let got_tag = reader.u16()?;
        if got_tag != tag {
            return Err(invalid("a reply to another request"));
        }
        if got == RLERROR {
            return Err(Error::Errno(reader.u32()?));
        }
        if got != kind + 1 {
            return Err(invalid("a reply of another type"));
        }
        Ok(reader)
    }
}

fn invalid(what: &str) -> Error {
    Error::Io(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("the server answered {what}"),
    ))
}

/// A message's fields, read in order.
struct Reader(Vec<u8>, usize);

impl Reader {
    fn bytes(&mut self, len: usize) -> Result<&[u8]> {
        let end = self.1 + len;
        if end > self.0.len() {
            return Err(invalid("a message shorter than its fields"));
        }
        let bytes = &self.0[self.1..end];
        self.1 = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }

    fn string(&mut self) -> Result<String> {
        let len = usize::from(self.u16()?);
        let bytes = self.bytes(len)?.to_vec();
        String::from_utf8(bytes).map_err(|_| invalid("a name that isn't UTF-8"))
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
    put_u16(out, u16::try_from(text.len()).expect("a length that fits"));
    out.extend_from_slice(text.as_bytes());
}
