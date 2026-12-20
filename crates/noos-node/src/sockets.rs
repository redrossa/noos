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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SocketName(String);

impl SocketName {
    pub const MAX_LEN: usize = 32;

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SocketName {
    type Err = Error;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcpAddress {
    text: String,
    host: TcpHost,
    port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TcpHost {
    V4(Ipv4Addr),
    V6(Ipv6Addr),
    Localhost,
}

impl FromStr for TcpAddress {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let invalid = || Error::InvalidTcpAddress {
            input: input.to_owned(),
        };
        let rest = input.strip_prefix("tcp:").ok_or_else(invalid)?;

        let (host, port) = if let Some(bracketed) = rest.strip_prefix('[') {
            let (inside, after) = bracketed.split_once(']').ok_or_else(invalid)?;
            let port = after.strip_prefix(':').ok_or_else(invalid)?;
            (TcpHost::V6(inside.parse().map_err(|_| invalid())?), port)
        } else {
            let (host, port) = rest.split_once(':').ok_or_else(invalid)?;
            let host = if host == "localhost" {
                TcpHost::Localhost
            } else {
                TcpHost::V4(host.parse().map_err(|_| invalid())?)
            };
            (host, port)
        };

        let digits = !port.is_empty()
            && port.len() <= 5
            && port.bytes().all(|b| b.is_ascii_digit())
            && !port.starts_with('0');
        let port: u16 = if digits {
            port.parse().map_err(|_| invalid())?
        } else {
            return Err(invalid());
        };

        Ok(TcpAddress {
            text: input.to_owned(),
            host,
            port,
        })
    }
}

impl TcpAddress {
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    #[must_use]
    pub fn is_loopback(&self) -> bool {
        match self.host {
            TcpHost::V4(ip) => ip == Ipv4Addr::LOCALHOST,
            TcpHost::V6(ip) => ip == Ipv6Addr::LOCALHOST,
            TcpHost::Localhost => true,
        }
    }

    #[must_use]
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

    #[must_use]
    pub fn is_localhost(&self) -> bool {
        self.host == TcpHost::Localhost
    }
}

impl fmt::Display for TcpAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    Unix(PathBuf),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exposed {
    pub name: SocketName,
    pub address: Address,
}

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

const FILE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    exposed: Vec<StoredSocket>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unexposed: Vec<StoredUnexposed>,
}

#[derive(Serialize, Deserialize)]
struct StoredUnexposed {
    name: String,
    at: u64,
}

#[derive(Serialize, Deserialize)]
struct StoredSocket {
    name: String,
    path: PathBuf,
    #[serde(default)]
    exposed_at: u64,
}

pub(crate) fn address_text(address: &Address) -> String {
    match address {
        Address::Unix(path) => path.to_string_lossy().into_owned(),
        Address::Tcp(tcp) => tcp.to_string(),
    }
}

pub(crate) fn address_from_text(text: &str) -> Result<Address> {
    if text.starts_with("tcp:") {
        return text.parse().map(Address::Tcp);
    }
    Ok(Address::Unix(PathBuf::from(text)))
}

pub(crate) type Stamped = Vec<(SocketName, u64)>;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Exposing {
    Exposed,
    InsideDataDir(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    NotExposed,
    CouldNotConnect,
}

pub(crate) trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

const TCP_CONNECT_LIMIT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) struct ExposedStore {
    path: PathBuf,
    data_dir: PathBuf,
    names: Mutex<Names>,
    clock: Option<u64>,
}

#[derive(Debug, Clone, Default)]
struct Names {
    exposed: BTreeMap<SocketName, Held>,
    unexposed: BTreeMap<SocketName, u64>,
}

#[derive(Debug, Clone)]
struct Held {
    address: Address,
    at: u64,
}

impl ExposedStore {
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

    pub(crate) fn clocked(mut self, at: Option<u64>) -> ExposedStore {
        self.clock = at;
        self
    }

    fn now(&self) -> u64 {
        self.clock.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| {
                    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
                })
        })
    }

    pub(crate) fn expose(&self, name: SocketName, path: &Path) -> Result<Exposing> {
        let path = absolute_path(path)?;
        if path.starts_with(&self.data_dir) {
            return Ok(Exposing::InsideDataDir(path));
        }

        self.put(name, Address::Unix(path))?;
        Ok(Exposing::Exposed)
    }

    pub(crate) fn expose_tcp(&self, name: SocketName, address: TcpAddress) -> Result<()> {
        self.put(name, Address::Tcp(address))
    }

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

    pub(crate) async fn connect(&self, name: &str) -> Result<Box<dyn Duplex>, Refusal> {
        let name: SocketName = name.parse().map_err(|_| Refusal::NotExposed)?;
        let address = self
            .lock()
            .exposed
            .get(&name)
            .map(|held| held.address.clone())
            .ok_or(Refusal::NotExposed)?;

        match address {
            #[cfg(unix)]
            Address::Unix(path) => self.connect_unix(&path).await,
            #[cfg(not(unix))]
            Address::Unix(_) => Err(Refusal::CouldNotConnect),
            Address::Tcp(tcp) => connect_tcp(&tcp)
                .await
                .map(|stream| Box::new(stream) as Box<dyn Duplex>)
                .ok_or(Refusal::CouldNotConnect),
        }
    }

    #[cfg(unix)]
    async fn connect_unix(&self, path: &Path) -> Result<Box<dyn Duplex>, Refusal> {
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

    fn lock(&self) -> MutexGuard<'_, Names> {
        self.names.lock().expect("exposed names lock")
    }
}

async fn connect_tcp(address: &TcpAddress) -> Option<TcpStream> {
    let attempts = async {
        for addr in address.socket_addrs() {
            if let Ok(stream) = TcpStream::connect(addr).await {
                let _ = stream.set_nodelay(true);
                return Some(stream);
            }
        }
        None
    };
    timeout(TCP_CONNECT_LIMIT, attempts).await.ok().flatten()
}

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
        let root = std::path::absolute("/").expect("the root, absolute");
        assert_eq!(
            absolute_path(Path::new("/x/../../y")).unwrap(),
            root.join("y")
        );
        assert_eq!(absolute_path(Path::new("/")).unwrap(), root);
    }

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

    #[test]
    fn a_file_of_another_version_is_refused() {
        let dir = TempDir::new().expect("a temp dir");
        let file = dir.path().join("exposed.json");
        std::fs::write(&file, r#"{"version":2,"exposed":[]}"#).unwrap();

        assert!(ExposedStore::open(file, dir.path()).is_err());
    }
}
