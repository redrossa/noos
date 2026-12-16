//! The sockets a node offers its members, Unix sockets and TCP addresses, by name, and where it
//! keeps those names.
//!
//! # The problem
//!
//! A program on one device, such as an agent runtime, listens on a Unix socket there, or a model
//! server on a TCP port, and a person wants to reach it from another of their devices without
//! publishing it to the internet. Nothing outside that device can connect to a Unix socket, or to
//! a port that listens on loopback only, so the node on it connects for them: `noos expose` gives
//! a socket a name, and a member's `noos forward` asks this node for that name (see
//! [`forward`](crate::forward)).
//!
//! A TCP address is written `tcp:<HOST>:<PORT>` ([`TcpAddress`]) and kept as it was given. Its
//! host `localhost` is 127.0.0.1 and `::1`, tried in that order, without asking the system's
//! resolver, so what it stands for doesn't depend on a hosts file.
//!
//! # What a node connects to
//!
//! Only the paths and TCP addresses `noos expose` gave it, as the user the node runs as: a member
//! names a socket, never a path or an address. Nothing need listen at a TCP address when it is
//! exposed; one that nothing accepts on is found out when a member asks for it. And never a socket
//! in the node's own data folder, which holds the socket that controls the node. That is checked
//! twice:
//!
//! - when a name is exposed, on the path's absolute form without following symbolic links, so
//!   `noos expose` refuses it there and then;
//! - when a member asks for the name, on the path the socket's symbolic links lead to, since a
//!   link can be made, or changed, after the name was exposed. The node then connects to that
//!   resolved path rather than the one it was given, so the link can't change in between.
//!
//! # What is kept
//!
//! Each name with its path or address, in [`Config::exposed_path`](crate::Config::exposed_path), so the
//! names survive a restart. Leaving or joining a network doesn't change them: they belong to the
//! device, not to the network. Written the way the network record is: a private temp file,
//! synced, renamed over the old one.
//!
//! Beside each name, when it was exposed, and for each name that was unexposed, when, both by
//! this node's clock, in milliseconds since the Unix epoch: a name belongs to the node that
//! exposed it last, wherever that was (see [`services`](crate::services)), and a name given up is
//! given up for the nodes it was taken from too.

use std::{
    collections::BTreeMap,
    fmt, io,
    io::Write,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Component, Path, PathBuf},
    str::FromStr,
    sync::{Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};

use crate::{Error, Result, fs};

/// The name a node offers one of its Unix sockets under: what `noos expose` gives it and
/// `noos forward` asks for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SocketName(String);

impl SocketName {
    /// The longest a name may be, in characters.
    pub const MAX_LEN: usize = 32;

    /// The name, as it was given.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SocketName {
    type Err = Error;

    /// 1 to [`MAX_LEN`](Self::MAX_LEN) lowercase ASCII letters, digits and `-`, starting with a
    /// letter; anything else is [`Error::InvalidSocketName`].
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let bytes = input.as_bytes();
        let valid = (1..=Self::MAX_LEN).contains(&bytes.len())
            && bytes[0].is_ascii_lowercase()
            && bytes
                .iter()
                .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');

        if !valid {
            return Err(Error::InvalidSocketName {
                input: input.to_owned(),
            });
        }
        Ok(SocketName(input.to_owned()))
    }
}

impl fmt::Display for SocketName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A TCP address as `noos expose` and `noos forward` take it: `tcp:<HOST>:<PORT>`.
///
/// `<HOST>` is an IPv4 address, an IPv6 address in brackets such as `[::1]`, or `localhost`, and
/// `<PORT>` is 1 to 65535, without leading zeros. It is shown as it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcpAddress {
    /// The address as it was given, `tcp:` included.
    text: String,
    host: TcpHost,
    port: u16,
}

/// A [`TcpAddress`]'s host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TcpHost {
    V4(Ipv4Addr),
    V6(Ipv6Addr),
    /// `localhost`, which is 127.0.0.1 and `::1`.
    Localhost,
}

impl FromStr for TcpAddress {
    type Err = Error;

    /// Anything not of the form `tcp:<HOST>:<PORT>` is [`Error::InvalidTcpAddress`].
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let invalid = || Error::InvalidTcpAddress {
            input: input.to_owned(),
        };
        let rest = input.strip_prefix("tcp:").ok_or_else(invalid)?;

        let (host, port) = match rest.strip_prefix('[') {
            Some(bracketed) => {
                let (inside, after) = bracketed.split_once(']').ok_or_else(invalid)?;
                let port = after.strip_prefix(':').ok_or_else(invalid)?;
                (TcpHost::V6(inside.parse().map_err(|_| invalid())?), port)
            }
            None => {
                let (host, port) = rest.split_once(':').ok_or_else(invalid)?;
                let host = if host == "localhost" {
                    TcpHost::Localhost
                } else {
                    TcpHost::V4(host.parse().map_err(|_| invalid())?)
                };
                (host, port)
            }
        };

        // Digits only, so no sign, and no leading zero, so no 0 either.
        let digits = !port.is_empty()
            && port.len() <= 5
            && port.bytes().all(|b| b.is_ascii_digit())
            && !port.starts_with('0');
        let port: u16 = match digits {
            true => port.parse().map_err(|_| invalid())?,
            false => return Err(invalid()),
        };

        Ok(TcpAddress {
            text: input.to_owned(),
            host,
            port,
        })
    }
}

impl TcpAddress {
    /// The `<PORT>` of the address.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Whether its host is a loopback address a program on this machine connects to: `127.0.0.1`,
    /// `::1` however it is written, or `localhost`.
    pub fn is_loopback(&self) -> bool {
        match self.host {
            TcpHost::V4(ip) => ip == Ipv4Addr::LOCALHOST,
            TcpHost::V6(ip) => ip == Ipv6Addr::LOCALHOST,
            TcpHost::Localhost => true,
        }
    }

    /// The socket addresses it stands for, in the order to try them: `localhost` is 127.0.0.1,
    /// then `::1`, without asking the system's resolver.
    pub fn socket_addrs(&self) -> Vec<SocketAddr> {
        match self.host {
            TcpHost::V4(ip) => vec![SocketAddr::from((ip, self.port))],
            TcpHost::V6(ip) => vec![SocketAddr::from((ip, self.port))],
            TcpHost::Localhost => vec![
                SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, self.port)),
            ],
        }
    }

    /// Whether its host is `localhost`, which stands for more than one address.
    pub fn is_localhost(&self) -> bool {
        self.host == TcpHost::Localhost
    }
}

impl fmt::Display for TcpAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// Where a socket is on this machine: a Unix socket's path, or a TCP address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    /// A Unix socket at this path.
    Unix(PathBuf),
    /// A TCP address.
    Tcp(TcpAddress),
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Address::Unix(path) => write!(f, "{}", path.display()),
            Address::Tcp(tcp) => tcp.fmt(f),
        }
    }
}

/// One socket a node offers: the name it offers it under, and where it is on that node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exposed {
    /// The name members ask for.
    pub name: SocketName,
    /// Where the socket is: an absolute path, or a TCP address as it was given.
    pub address: Address,
}

/// `path` made absolute, relative to this process's directory, without `.` or `..` parts and
/// without a trailing separator, and without following symbolic links: the way noos shows a path.
///
/// A `..` above the root is the root, as it is to the system.
pub fn absolute_path(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;

    let mut clean = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => clean.push(component),
            Component::CurDir => (),
            Component::ParentDir => {
                clean.pop();
            }
            Component::Normal(part) => clean.push(part),
        }
    }
    Ok(clean)
}

/// The shape of [`Config::exposed_path`](crate::Config::exposed_path).
const FILE_VERSION: u32 = 1;

/// The file.
///
/// `unexposed` and each socket's `exposed_at` are newer than the rest, and default to none and 0
/// in a file an older release wrote. An older release reading this file leaves them out.
#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    exposed: Vec<StoredSocket>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unexposed: Vec<StoredUnexposed>,
}

/// A name that was unexposed, and when.
#[derive(Serialize, Deserialize)]
struct StoredUnexposed {
    name: String,
    at: u64,
}

/// One name as the file holds it.
///
/// `path` is a Unix socket's absolute path, or a TCP address as it was given, `tcp:` included: an
/// absolute path never starts with `tcp:`, so the two can't be confused, and a node on noos 0.1.13
/// or earlier, which knows only paths, still reads the file, and just can't connect to a TCP
/// address it takes for a path.
#[derive(Serialize, Deserialize)]
struct StoredSocket {
    name: String,
    path: PathBuf,
    #[serde(default)]
    exposed_at: u64,
}

/// The text an address is kept and reported as: see [`StoredSocket`].
pub(crate) fn address_text(address: &Address) -> String {
    match address {
        Address::Unix(path) => path.to_string_lossy().into_owned(),
        Address::Tcp(tcp) => tcp.to_string(),
    }
}

/// The address `text` stands for, kept or reported as [`address_text`] gives it.
pub(crate) fn address_from_text(text: &str) -> Result<Address> {
    if text.starts_with("tcp:") {
        return text.parse().map(Address::Tcp);
    }
    Ok(Address::Unix(PathBuf::from(text)))
}

/// Names, each with a time in milliseconds since the Unix epoch, ordered by name.
pub(crate) type Stamped = Vec<(SocketName, u64)>;

/// What [`ExposedStore::expose`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Exposing {
    /// The name now has the address.
    Exposed,
    /// The path is inside the data folder, so nothing changed. Carries the path, absolute.
    InsideDataDir(PathBuf),
}

/// Why a node won't join a connection to the socket a name stands for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// It doesn't expose that name.
    NotExposed,
    /// It does, and nothing accepted the connection, or the path leads into its data folder.
    CouldNotConnect,
}

/// A connection to an exposed socket, a Unix socket's or a TCP address's.
pub(crate) trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

/// How long a node tries to connect to an exposed TCP address, all its addresses together, before
/// it gives up: well within the time a member allows it to answer.
const TCP_CONNECT_LIMIT: Duration = Duration::from_secs(5);

/// The names this node offers its sockets under, in memory and in its data folder.
#[derive(Debug)]
pub(crate) struct ExposedStore {
    /// `<data_dir>/exposed.json`.
    path: PathBuf,
    /// The data folder, absolute, as [`absolute_path`] gives it.
    data_dir: PathBuf,
    names: Mutex<Names>,
    /// The time to stamp names with instead of the clock's, for tests.
    clock: Option<u64>,
}

/// What the store holds.
#[derive(Debug, Clone, Default)]
struct Names {
    /// Each name with its address and when it was exposed.
    exposed: BTreeMap<SocketName, Held>,
    /// Each name that was unexposed and not exposed since, with when.
    unexposed: BTreeMap<SocketName, u64>,
}

#[derive(Debug, Clone)]
struct Held {
    address: Address,
    at: u64,
}

impl ExposedStore {
    /// The names kept at `path`, for a node whose data folder is `data_dir`.
    ///
    /// No file is no names. A file this build can't read stops the node from starting, as the
    /// network record does: a node that started over would write its first new name over every
    /// name it couldn't read.
    pub(crate) fn open(path: PathBuf, data_dir: &Path) -> Result<ExposedStore> {
        fs::remove_if_present(&temp_path(&path))?;
        let names = read_file(&path)?;

        Ok(ExposedStore {
            path,
            data_dir: absolute_path(data_dir)?,
            names: Mutex::new(names),
            clock: None,
        })
    }

    /// This store, stamping names with `at` instead of the clock's time when it is `Some`: what
    /// [`Config::test_exposed_at`](crate::Config::test_exposed_at) asks for.
    pub(crate) fn clocked(mut self, at: Option<u64>) -> ExposedStore {
        self.clock = at;
        self
    }

    /// The time now, by this node's clock, in milliseconds since the Unix epoch.
    fn now(&self) -> u64 {
        self.clock.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| {
                    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
                })
        })
    }

    /// Offer the socket at `path`, absolute, as `name`, replacing what `name` had, unless `path`
    /// is inside the data folder.
    pub(crate) fn expose(&self, name: SocketName, path: &Path) -> Result<Exposing> {
        let path = absolute_path(path)?;
        if path.starts_with(&self.data_dir) {
            return Ok(Exposing::InsideDataDir(path));
        }

        self.put(name, Address::Unix(path))?;
        Ok(Exposing::Exposed)
    }

    /// Offer the TCP address `address` as `name`, replacing what `name` had. Nothing need listen
    /// there yet.
    pub(crate) fn expose_tcp(&self, name: SocketName, address: TcpAddress) -> Result<()> {
        self.put(name, Address::Tcp(address))
    }

    /// `name` with `address`, exposed now, as exposing it anew always is.
    fn put(&self, name: SocketName, address: Address) -> Result<()> {
        let at = self.now();
        let mut names = self.lock();
        let mut changed = names.clone();
        changed.unexposed.remove(&name);
        changed.exposed.insert(name, Held { address, at });
        write_file(&self.path, &changed)?;
        *names = changed;

        Ok(())
    }

    /// Stop offering `name`, noting when. `false` when it wasn't offered.
    pub(crate) fn unexpose(&self, name: &SocketName) -> Result<bool> {
        let at = self.now();
        let mut names = self.lock();
        if !names.exposed.contains_key(name) {
            return Ok(false);
        }

        let mut changed = names.clone();
        changed.exposed.remove(name);
        changed.unexposed.insert(name.clone(), at);
        write_file(&self.path, &changed)?;
        *names = changed;

        Ok(true)
    }

    /// Stop offering `name` because another node took it: only while it is still the name
    /// exposed at `at`, so one exposed anew since is kept. Unlike [`unexpose`](Self::unexpose), it
    /// notes nothing: the node that took it holds the time that counts. `false` when nothing
    /// changed.
    pub(crate) fn give_up(&self, name: &SocketName, at: u64) -> Result<bool> {
        let mut names = self.lock();
        if names.exposed.get(name).is_none_or(|held| held.at != at) {
            return Ok(false);
        }

        let mut changed = names.clone();
        changed.exposed.remove(name);
        write_file(&self.path, &changed)?;
        *names = changed;

        Ok(true)
    }

    /// Every name with its address, ordered by name.
    pub(crate) fn list(&self) -> Vec<Exposed> {
        self.lock()
            .exposed
            .iter()
            .map(|(name, held)| Exposed {
                name: name.clone(),
                address: held.address.clone(),
            })
            .collect()
    }

    /// The port of the TCP address each exposed name is at, `None` for a Unix socket's path,
    /// ordered by name.
    pub(crate) fn ports(&self) -> BTreeMap<SocketName, u16> {
        self.lock()
            .exposed
            .iter()
            .filter_map(|(name, held)| match &held.address {
                Address::Tcp(tcp) => Some((name.clone(), tcp.port())),
                Address::Unix(_) => None,
            })
            .collect()
    }

    /// When each name was exposed, and when each name that was unexposed and not exposed since
    /// was unexposed, each ordered by name.
    pub(crate) fn times(&self) -> (Stamped, Stamped) {
        let names = self.lock();
        let exposed = names
            .exposed
            .iter()
            .map(|(name, held)| (name.clone(), held.at))
            .collect();
        let unexposed = names
            .unexposed
            .iter()
            .map(|(name, at)| (name.clone(), *at))
            .collect();
        (exposed, unexposed)
    }

    /// Connect to the socket `name` stands for, as [the module](self) says: only to a name
    /// this node exposes, and never into its data folder.
    pub(crate) async fn connect(&self, name: &str) -> Result<Box<dyn Duplex>, Refusal> {
        let name: SocketName = name.parse().map_err(|_| Refusal::NotExposed)?;
        let address = self
            .lock()
            .exposed
            .get(&name)
            .map(|held| held.address.clone())
            .ok_or(Refusal::NotExposed)?;

        match address {
            Address::Unix(path) => self.connect_unix(&path).await,
            Address::Tcp(tcp) => connect_tcp(&tcp)
                .await
                .map(|stream| Box::new(stream) as Box<dyn Duplex>)
                .ok_or(Refusal::CouldNotConnect),
        }
    }

    /// Connect to the Unix socket at `path`, unless it leads into the data folder.
    #[cfg(unix)]
    async fn connect_unix(&self, path: &Path) -> Result<Box<dyn Duplex>, Refusal> {
        // Where the links lead now, which is also what is connected to: a link changed after
        // this can't lead the connection anywhere else.
        let real = std::fs::canonicalize(path).map_err(|_| Refusal::CouldNotConnect)?;
        let real_dir = std::fs::canonicalize(&self.data_dir).unwrap_or(self.data_dir.clone());
        if real.starts_with(&real_dir) || real.starts_with(&self.data_dir) {
            return Err(Refusal::CouldNotConnect);
        }

        match tokio::net::UnixStream::connect(&real).await {
            Ok(stream) => Ok(Box::new(stream)),
            Err(_) => Err(Refusal::CouldNotConnect),
        }
    }

    /// Windows has no Unix sockets, so a path, which only a file copied from elsewhere could hold
    /// there, is never connected to.
    #[cfg(not(unix))]
    async fn connect_unix(&self, _path: &Path) -> Result<Box<dyn Duplex>, Refusal> {
        Err(Refusal::CouldNotConnect)
    }

    fn lock(&self) -> MutexGuard<'_, Names> {
        self.names.lock().expect("exposed names lock")
    }
}

/// A connection to `address`: to the first of its socket addresses that accepts one, within
/// [`TCP_CONNECT_LIMIT`]. `None` when none does.
async fn connect_tcp(address: &TcpAddress) -> Option<TcpStream> {
    let attempts = async {
        for addr in address.socket_addrs() {
            if let Ok(stream) = TcpStream::connect(addr).await {
                // Small writes, such as a request line, go out as they are written.
                let _ = stream.set_nodelay(true);
                return Some(stream);
            }
        }
        None
    };
    timeout(TCP_CONNECT_LIMIT, attempts).await.ok().flatten()
}

/// The names kept at `path`: none when there is no file.
fn read_file(path: &Path) -> Result<Names> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Names::default()),
        Err(err) => return Err(Error::Io(err)),
    };
    let unreadable = |why: String| {
        Error::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} could not be read: {why}", path.display()),
        ))
    };

    let stored: StoredFile =
        serde_json::from_str(&text).map_err(|err| unreadable(err.to_string()))?;
    if stored.version != FILE_VERSION {
        return Err(unreadable(format!(
            "version {} is not one this build knows",
            stored.version
        )));
    }

    let exposed = stored
        .exposed
        .into_iter()
        .map(|socket| {
            let name = socket
                .name
                .parse()
                .map_err(|err: Error| unreadable(err.to_string()))?;
            let address = match socket.path.to_str() {
                Some(text) => address_from_text(text),
                None => Ok(Address::Unix(socket.path)),
            }
            .map_err(|err| unreadable(err.to_string()))?;
            let at = socket.exposed_at;
            Ok((name, Held { address, at }))
        })
        .collect::<Result<_>>()?;
    let unexposed = stored
        .unexposed
        .into_iter()
        .map(|gone| {
            let name = gone
                .name
                .parse()
                .map_err(|err: Error| unreadable(err.to_string()))?;
            Ok((name, gone.at))
        })
        .collect::<Result<_>>()?;

    Ok(Names { exposed, unexposed })
}

/// Save `names` to `path`: a private temp file, synced, renamed over the old one. Nothing to
/// keep is no file at all.
fn write_file(path: &Path, names: &Names) -> Result<()> {
    if names.exposed.is_empty() && names.unexposed.is_empty() {
        fs::remove_if_present(path)?;
    } else {
        let stored = StoredFile {
            version: FILE_VERSION,
            exposed: names
                .exposed
                .iter()
                .map(|(name, held)| StoredSocket {
                    name: name.to_string(),
                    path: match &held.address {
                        Address::Unix(path) => path.clone(),
                        address @ Address::Tcp(_) => PathBuf::from(address_text(address)),
                    },
                    exposed_at: held.at,
                })
                .collect(),
            unexposed: names
                .unexposed
                .iter()
                .map(|(name, at)| StoredUnexposed {
                    name: name.to_string(),
                    at: *at,
                })
                .collect(),
        };
        let bytes = serde_json::to_vec_pretty(&stored).map_err(|err| {
            Error::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} could not be encoded: {err}", path.display()),
            ))
        })?;

        let temp = temp_path(path);
        fs::remove_if_present(&temp)?;
        let mut file = fs::create_private_file(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);

        std::fs::rename(&temp, path)?;
    }

    if let Some(dir) = path.parent() {
        fs::sync_dir(dir)?;
    }
    Ok(())
}

/// The file a half-finished write leaves behind.
fn temp_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn name(text: &str) -> SocketName {
        text.parse().expect("a valid name")
    }

    #[test]
    fn a_path_is_made_absolute_without_dot_parts() {
        let cwd = std::env::current_dir().expect("this process's directory");

        assert_eq!(
            absolute_path(Path::new("a/./b/../c/")).unwrap(),
            cwd.join("a/c")
        );
        // A root as this platform writes one: `/` on Unix, the current drive's on Windows.
        let root = std::path::absolute("/").expect("the root, absolute");
        assert_eq!(
            absolute_path(Path::new("/x/../../y")).unwrap(),
            root.join("y")
        );
        assert_eq!(absolute_path(Path::new("/")).unwrap(), root);
    }

    /// What is exposed is kept, in name order, and read back as it was.
    #[test]
    fn exposed_names_are_kept_and_read_back() {
        let dir = TempDir::new().expect("a temp dir");
        let data_dir = dir.path().join("noos");
        let file = dir.path().join("exposed.json");
        let store = ExposedStore::open(file.clone(), &data_dir).unwrap();

        let sockets = dir.path().join("sockets");
        store.expose(name("web"), &sockets.join("w.sock")).unwrap();
        store.expose(name("db"), &sockets.join("d.sock")).unwrap();
        store.expose(name("web"), &sockets.join("w2.sock")).unwrap();
        let model: TcpAddress = "tcp:[::1]:11434".parse().unwrap();
        store.expose_tcp(name("model"), model.clone()).unwrap();

        let reopened = ExposedStore::open(file, &data_dir).unwrap();
        let listed: Vec<(String, Address)> = reopened
            .list()
            .into_iter()
            .map(|socket| (socket.name.to_string(), socket.address))
            .collect();
        assert_eq!(
            listed,
            [
                ("db".to_owned(), Address::Unix(sockets.join("d.sock"))),
                ("model".to_owned(), Address::Tcp(model)),
                ("web".to_owned(), Address::Unix(sockets.join("w2.sock"))),
            ],
        );
    }

    /// A TCP address keeps the text it was given, and stands for the socket addresses its host
    /// does: `localhost` for 127.0.0.1 and then `::1`.
    #[test]
    fn a_tcp_address_is_read_and_shown_as_given() {
        let address: TcpAddress = "tcp:[0:0::1]:80".parse().unwrap();
        assert_eq!(address.to_string(), "tcp:[0:0::1]:80");
        assert!(address.is_loopback());
        assert_eq!(address.socket_addrs(), ["[::1]:80".parse().unwrap()]);

        let address: TcpAddress = "tcp:localhost:8080".parse().unwrap();
        assert!(address.is_loopback());
        assert_eq!(
            address.socket_addrs(),
            [
                "127.0.0.1:8080".parse().unwrap(),
                "[::1]:8080".parse().unwrap()
            ]
        );

        for other in ["tcp:127.0.0.2:80", "tcp:0.0.0.0:80", "tcp:[::]:80"] {
            let address: TcpAddress = other.parse().unwrap();
            assert!(!address.is_loopback(), "{other}");
        }
    }

    /// A file of a version this build doesn't know is refused rather than written over.
    #[test]
    fn a_file_of_another_version_is_refused() {
        let dir = TempDir::new().expect("a temp dir");
        let file = dir.path().join("exposed.json");
        std::fs::write(&file, r#"{"version":2,"exposed":[]}"#).unwrap();

        assert!(ExposedStore::open(file, dir.path()).is_err());
    }
}
