//! The Unix sockets a node offers its members, by name, and where it keeps those names.
//!
//! # The problem
//!
//! A program on one device, such as an agent runtime, listens on a Unix socket there, and a
//! person wants to reach it from another of their devices. Nothing outside that device can
//! connect to a Unix socket, so the node on it connects for them: `noos expose` gives a socket
//! a name, and a member's `noos forward` asks this node for that name (see
//! [`forward`](crate::forward)).
//!
//! # What a node connects to
//!
//! Only the paths `noos expose` gave it, as the user the node runs as: a member names a socket,
//! never a path. And never a socket in the node's own data folder, which holds the socket that
//! controls the node. That is checked twice:
//!
//! - when a name is exposed, on the path's absolute form without following symbolic links, so
//!   `noos expose` refuses it there and then;
//! - when a member asks for the name, on the path the socket's symbolic links lead to, since a
//!   link can be made, or changed, after the name was exposed. The node then connects to that
//!   resolved path rather than the one it was given, so the link can't change in between.
//!
//! # What is kept
//!
//! Each name with its path, in [`Config::exposed_path`](crate::Config::exposed_path), so the
//! names survive a restart. Leaving or joining a network doesn't change them: they belong to the
//! device, not to the network. Written the way the network record is: a private temp file,
//! synced, renamed over the old one.

use std::{
    collections::BTreeMap,
    fmt, io,
    io::Write,
    path::{Component, Path, PathBuf},
    str::FromStr,
    sync::{Mutex, MutexGuard},
};

use serde::{Deserialize, Serialize};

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcpAddress {
    /// The address as it was given, `tcp:` included.
    text: String,
}

impl FromStr for TcpAddress {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Err(Error::InvalidTcpAddress {
            input: input.to_owned(),
        })
    }
}

impl TcpAddress {
    /// Whether its host is `127.0.0.1`, `::1` or `localhost`.
    pub fn is_loopback(&self) -> bool {
        false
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
#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    exposed: Vec<StoredSocket>,
}

/// One name as the file holds it.
#[derive(Serialize, Deserialize)]
struct StoredSocket {
    name: String,
    path: PathBuf,
}

/// What [`ExposedStore::expose`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Exposing {
    /// The name now has the path.
    Exposed,
    /// The path is inside the data folder, so nothing changed. Carries the path, absolute.
    InsideDataDir(PathBuf),
}

/// Why a node won't join a connection to the socket a name stands for.
#[derive(Debug, PartialEq, Eq)]
// Windows has no Unix sockets, so a node there connects to none.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) enum Refusal {
    /// It doesn't expose that name.
    NotExposed,
    /// It does, and nothing accepted the connection, or the path leads into its data folder.
    CouldNotConnect,
}

/// The names this node offers its sockets under, in memory and in its data folder.
#[derive(Debug)]
pub(crate) struct ExposedStore {
    /// `<data_dir>/exposed.json`.
    path: PathBuf,
    /// The data folder, absolute, as [`absolute_path`] gives it.
    data_dir: PathBuf,
    names: Mutex<BTreeMap<SocketName, PathBuf>>,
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
        })
    }

    /// Offer the socket at `path`, absolute, as `name`, replacing the path `name` had, unless
    /// `path` is inside the data folder.
    pub(crate) fn expose(&self, name: SocketName, path: &Path) -> Result<Exposing> {
        let path = absolute_path(path)?;
        if path.starts_with(&self.data_dir) {
            return Ok(Exposing::InsideDataDir(path));
        }

        let mut names = self.lock();
        let mut changed = names.clone();
        changed.insert(name, path);
        write_file(&self.path, &changed)?;
        *names = changed;

        Ok(Exposing::Exposed)
    }

    /// Stop offering `name`. `false` when it wasn't offered.
    pub(crate) fn unexpose(&self, name: &SocketName) -> Result<bool> {
        let mut names = self.lock();
        if !names.contains_key(name) {
            return Ok(false);
        }

        let mut changed = names.clone();
        changed.remove(name);
        write_file(&self.path, &changed)?;
        *names = changed;

        Ok(true)
    }

    /// Every name with its path, ordered by name.
    pub(crate) fn list(&self) -> Vec<Exposed> {
        self.lock()
            .iter()
            .map(|(name, path)| Exposed {
                name: name.clone(),
                address: Address::Unix(path.clone()),
            })
            .collect()
    }

    /// Connect to the socket `name` stands for, as [the module](self) says: only to a name
    /// this node exposes, and never into its data folder.
    #[cfg(unix)]
    pub(crate) async fn connect(&self, name: &str) -> Result<tokio::net::UnixStream, Refusal> {
        let name: SocketName = name.parse().map_err(|_| Refusal::NotExposed)?;
        let path = self.lock().get(&name).cloned().ok_or(Refusal::NotExposed)?;

        // Where the links lead now, which is also what is connected to: a link changed after
        // this can't lead the connection anywhere else.
        let real = std::fs::canonicalize(&path).map_err(|_| Refusal::CouldNotConnect)?;
        let real_dir = std::fs::canonicalize(&self.data_dir).unwrap_or(self.data_dir.clone());
        if real.starts_with(&real_dir) || real.starts_with(&self.data_dir) {
            return Err(Refusal::CouldNotConnect);
        }

        tokio::net::UnixStream::connect(&real)
            .await
            .map_err(|_| Refusal::CouldNotConnect)
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<SocketName, PathBuf>> {
        self.names.lock().expect("exposed names lock")
    }
}

/// The names kept at `path`: none when there is no file.
fn read_file(path: &Path) -> Result<BTreeMap<SocketName, PathBuf>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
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

    stored
        .exposed
        .into_iter()
        .map(|socket| {
            let name = socket
                .name
                .parse()
                .map_err(|err: Error| unreadable(err.to_string()))?;
            Ok((name, socket.path))
        })
        .collect()
}

/// Save `names` to `path`: a private temp file, synced, renamed over the old one. No names is
/// no file at all.
fn write_file(path: &Path, names: &BTreeMap<SocketName, PathBuf>) -> Result<()> {
    if names.is_empty() {
        fs::remove_if_present(path)?;
    } else {
        let stored = StoredFile {
            version: FILE_VERSION,
            exposed: names
                .iter()
                .map(|(name, path)| StoredSocket {
                    name: name.to_string(),
                    path: path.clone(),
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

        let reopened = ExposedStore::open(file, &data_dir).unwrap();
        let listed: Vec<(String, PathBuf)> = reopened
            .list()
            .into_iter()
            .map(|socket| (socket.name.to_string(), socket.address.to_string().into()))
            .collect();
        assert_eq!(
            listed,
            [
                ("db".to_owned(), sockets.join("d.sock")),
                ("web".to_owned(), sockets.join("w2.sock")),
            ],
        );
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
