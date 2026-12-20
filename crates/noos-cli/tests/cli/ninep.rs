#![allow(dead_code)]

use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};
#[cfg(unix)]
use std::{os::unix::net::UnixStream, path::Path};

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

pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_TRUNC: u32 = 0o1000;

#[derive(Debug)]
pub enum Error {
    Errno(u32),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub qid_type: u8,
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

const ROOT: u32 = 0;

const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

trait Stream: Read + Write + Send {}

impl<T: Read + Write + Send> Stream for T {}

pub struct Client {
    stream: Box<dyn Stream>,
    msize: u32,
    version: String,
    next_fid: u32,
}

impl Client {
    #[cfg(unix)]
    pub fn connect(socket: &Path) -> Result<Client> {
        Self::connect_as(socket, "9P2000.L")
    }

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

    pub fn connect_tcp(address: SocketAddr, aname: &str) -> Result<Client> {
        let mut client = Self::open_tcp(address)?;
        client.attach(aname)?;
        Ok(client)
    }

    pub fn open_tcp(address: SocketAddr) -> Result<Client> {
        let stream = TcpStream::connect_timeout(&address, REPLY_TIMEOUT)?;
        stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
        stream.set_nodelay(true)?;
        Self::versioned(Box::new(stream), "9P2000.L")
    }

    fn versioned(stream: Box<dyn Stream>, version: &str) -> Result<Client> {
        let mut client = Client {
            stream,
            msize: 64 * 1024,
            version: String::new(),
            next_fid: ROOT + 1,
        };

        let body = Body::default().u32(client.msize).str(version);
        let mut reply = client.request_tagged(TVERSION, u16::MAX, &body.0)?;
        client.msize = reply.u32()?.min(client.msize);
        client.version = reply.string()?;
        Ok(client)
    }

    pub fn attach(&mut self, aname: &str) -> Result<()> {
        let body = Body::default()
            .u32(ROOT)
            .u32(NOFID)
            .str("")
            .str(aname)
            .u32(NOFID);
        self.request(TATTACH, &body.0).map(drop)
    }

    pub fn statfs_fid(&mut self, fid: u32) -> Result<u32> {
        let body = Body::default().u32(fid);
        let mut reply = self.request(TSTATFS, &body.0)?;
        reply.u32()
    }

    pub fn root() -> u32 {
        ROOT
    }

    pub fn version(&self) -> &str {
        &self.version
    }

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

    pub fn walk_names(&mut self, fid: u32, newfid: u32, names: &[&str]) -> Result<u16> {
        let mut body = Body::default()
            .u32(fid)
            .u32(newfid)
            .u16(u16::try_from(names.len()).expect("a length that fits"));
        for name in names {
            body = body.str(name);
        }
        let mut reply = self.request(TWALK, &body.0)?;
        reply.u16()
    }

    pub fn lopen(&mut self, fid: u32, flags: u32) -> Result<()> {
        let body = Body::default().u32(fid).u32(flags);
        self.request(TLOPEN, &body.0).map(drop)
    }

    pub fn open(&mut self, path: &str, flags: u32) -> Result<u32> {
        let fid = self.walk(path)?;
        if let Err(err) = self.lopen(fid, flags) {
            let _ = self.clunk(fid);
            return Err(err);
        }
        Ok(fid)
    }

    pub fn read_at(&mut self, fid: u32, offset: u64, count: u32) -> Result<Vec<u8>> {
        let body = Body::default()
            .u32(fid)
            .u64(offset)
            .u32(count.min(self.msize - 24));
        let mut reply = self.request(TREAD, &body.0)?;
        let count = reply.u32()? as usize;
        Ok(reply.bytes(count)?.to_vec())
    }

    pub fn read_fid(&mut self, fid: u32) -> Result<Vec<u8>> {
        let mut contents = Vec::new();
        loop {
            let body = Body::default()
                .u32(fid)
                .u64(contents.len() as u64)
                .u32(self.msize - 24);
            let mut reply = self.request(TREAD, &body.0)?;
            let count = reply.u32()? as usize;
            if count == 0 {
                return Ok(contents);
            }
            contents.extend_from_slice(reply.bytes(count)?);
        }
    }

    pub fn readdir_fid(&mut self, fid: u32) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let mut offset = 0;
        loop {
            let body = Body::default().u32(fid).u64(offset).u32(self.msize - 24);
            let mut reply = self.request(TREADDIR, &body.0)?;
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

    pub fn write_fid(&mut self, fid: u32, bytes: &[u8]) -> Result<u32> {
        let body = Body::default()
            .u32(fid)
            .u64(0)
            .u32(u32::try_from(bytes.len()).expect("a length that fits"))
            .raw(bytes);
        let mut reply = self.request(TWRITE, &body.0)?;
        reply.u32()
    }

    pub fn getattr_fid(&mut self, fid: u32) -> Result<Attr> {
        let body = Body::default().u32(fid).u64(0x7ff);
        let mut reply = self.request(TGETATTR, &body.0)?;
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

    pub fn clunk(&mut self, fid: u32) -> Result<()> {
        let body = Body::default().u32(fid);
        self.request(TCLUNK, &body.0).map(drop)
    }

    pub fn read(&mut self, path: &str) -> Result<Vec<u8>> {
        let fid = self.walk(path)?;
        let read = self.lopen(fid, O_RDONLY).and_then(|()| self.read_fid(fid));
        self.clunk(fid)?;
        read
    }

    pub fn read_text(&mut self, path: &str) -> Result<String> {
        let bytes = self.read(path)?;
        String::from_utf8(bytes)
            .map_err(|err| Error::Io(io::Error::new(io::ErrorKind::InvalidData, err)))
    }

    pub fn list(&mut self, path: &str) -> Result<Vec<String>> {
        let fid = self.walk(path)?;
        let listed = self
            .lopen(fid, O_RDONLY)
            .and_then(|()| self.readdir_fid(fid));
        self.clunk(fid)?;
        listed
    }

    pub fn getattr(&mut self, path: &str) -> Result<Attr> {
        let fid = self.walk(path)?;
        let attr = self.getattr_fid(fid);
        self.clunk(fid)?;
        attr
    }

    pub fn lcreate(&mut self, dir: &str, name: &str) -> Result<()> {
        self.in_dir(dir, name, TLCREATE, |body, _| {
            body.u32(O_WRONLY).u32(0o644).u32(0)
        })
    }

    pub fn mkdir(&mut self, dir: &str, name: &str) -> Result<()> {
        self.in_dir(dir, name, TMKDIR, |body, _| body.u32(0o755).u32(0))
    }

    pub fn unlinkat(&mut self, dir: &str, name: &str) -> Result<()> {
        self.in_dir(dir, name, TUNLINKAT, |body, _| body.u32(0))
    }

    pub fn renameat(&mut self, dir: &str, name: &str, to: &str) -> Result<()> {
        self.in_dir(dir, name, TRENAMEAT, |body, fid| body.u32(fid).str(to))
    }

    fn in_dir(
        &mut self,
        dir: &str,
        name: &str,
        kind: u8,
        tail: impl FnOnce(Body, u32) -> Body,
    ) -> Result<()> {
        let fid = self.walk(dir)?;
        let body = tail(Body::default().u32(fid).str(name), fid);
        let done = self.request(kind, &body.0).map(drop);
        self.clunk(fid)?;
        done
    }

    pub fn truncate(&mut self, path: &str, size: u64) -> Result<()> {
        let fid = self.walk(path)?;
        let mut body = Body::default()
            .u32(fid)
            .u32(0x8)
            .u32(0)
            .u32(0)
            .u32(0)
            .u64(size);
        for _ in 0..4 {
            body = body.u64(0);
        }
        let truncated = self.request(TSETATTR, &body.0).map(drop);
        self.clunk(fid)?;
        truncated
    }

    fn request(&mut self, kind: u8, body: &[u8]) -> Result<Reader> {
        self.request_tagged(kind, TAG, body)
    }

    fn request_tagged(&mut self, kind: u8, tag: u16, body: &[u8]) -> Result<Reader> {
        let message = Body::default()
            .u32(u32::try_from(7 + body.len()).expect("a message that fits"))
            .raw(&[kind])
            .u16(tag)
            .raw(body);
        self.stream.write_all(&message.0)?;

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

#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    fn u16(self, value: u16) -> Self {
        self.raw(&value.to_le_bytes())
    }

    fn u32(self, value: u32) -> Self {
        self.raw(&value.to_le_bytes())
    }

    fn u64(self, value: u64) -> Self {
        self.raw(&value.to_le_bytes())
    }

    fn str(self, text: &str) -> Self {
        self.u16(u16::try_from(text.len()).expect("a length that fits"))
            .raw(text.as_bytes())
    }
}
