//! Where a node keeps its state and how it reaches other nodes.

use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// Environment variable naming a node's data directory.
///
/// Unset means the OS default from [`Config::from_env`].
pub const ENV_HOME: &str = "NOOS_HOME";

/// Environment variable selecting a node's network mode.
///
/// `local` means [`NetworkMode::LocalOnly`]; unset means [`NetworkMode::N0`]. Anything
/// else is an error, so a typo cannot silently change how a node reaches other nodes.
pub const ENV_NETWORK: &str = "NOOS_NETWORK";

/// The value of [`ENV_NETWORK`] that means [`NetworkMode::LocalOnly`].
pub const NETWORK_LOCAL: &str = "local";

/// How a node reaches other nodes.
///
/// Chooses the [iroh preset] used by [`Node::spawn`](crate::Node::spawn).
///
/// [iroh preset]: iroh::endpoint::presets
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkMode {
    /// Use n0's public relay servers and address lookup: nodes can reach each other
    /// across the internet without being on the same network.
    ///
    /// This is iroh's `presets::N0`.
    #[default]
    N0,
    /// Direct connections only: no relays and no address lookup (iroh's
    /// `presets::Minimal`). Nodes must already be reachable on the local machine
    /// or the LAN.
    ///
    /// This is what tests use, so they need neither the internet nor n0's servers.
    LocalOnly,
}

/// Settings shared by [`Node`](crate::Node) and [`Client`](crate::Client).
///
/// The CLI finds its local node through the same `Config` the daemon was started with,
/// so both agree on where the state and the socket live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Directory holding this node's state: its secret key and its network record.
    /// Created on first use.
    pub data_dir: PathBuf,
    /// Unix domain socket the local node serves, and the only thing the CLI
    /// connects to.
    pub socket_path: PathBuf,
    /// How this node reaches other nodes.
    pub network: NetworkMode,
}

impl Config {
    /// A config with `data_dir` as its only setting.
    ///
    /// The socket is `<data_dir>/noos.sock` and the network mode is
    /// [`NetworkMode::N0`].
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Self {
            socket_path: data_dir.join("noos.sock"),
            data_dir,
            network: NetworkMode::default(),
        }
    }

    /// The config the environment describes.
    ///
    /// - [`ENV_HOME`]: the data directory. Unset (or empty) means
    ///   `$XDG_DATA_HOME/noos`, and if that is unset `$HOME/.local/share/noos`, or
    ///   `$HOME/Library/Application Support/noos` on macOS.
    /// - [`ENV_NETWORK`]: `local` for [`NetworkMode::LocalOnly`], unset for
    ///   [`NetworkMode::N0`], anything else is [`Error::InvalidNetworkMode`].
    ///
    /// Nothing is created or checked here: it is paths and a mode only, and
    /// [`Node::spawn`](crate::Node::spawn) is what creates the directory.
    ///
    /// [`Error::InvalidNetworkMode`]: crate::Error::InvalidNetworkMode
    pub fn from_env() -> Result<Config> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// [`Config::from_env`], reading the environment through `var` instead of the
    /// process environment.
    ///
    /// `var(name)` returns the variable's value, or `None` when it is unset; an
    /// empty value counts as unset. [`Config::from_env`] is this with the real
    /// process environment, and calling it with your own lookup is how a test
    /// checks the rules without mutating the environment it shares with every
    /// other test.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Config> {
        let data_dir = match value(&var, ENV_HOME) {
            Some(dir) => PathBuf::from(dir),
            None => default_data_dir(&var)?,
        };

        let network = match value(&var, ENV_NETWORK) {
            Some(value) if value == NETWORK_LOCAL => NetworkMode::LocalOnly,
            Some(value) => return Err(Error::InvalidNetworkMode { value }),
            None => NetworkMode::default(),
        };

        Ok(Config {
            network,
            ..Config::new(data_dir)
        })
    }

    /// Path of this node's ed25519 secret key, `<data_dir>/secret.key`.
    ///
    /// Written with mode `0600` (owner read/write only) so no other user on the
    /// machine can read it. Its absence means the node has not run yet.
    pub fn secret_key_path(&self) -> PathBuf {
        self.data_dir.join("secret.key")
    }

    /// Path of this node's network record, `<data_dir>/network.json`.
    ///
    /// It holds the [`NetworkId`](crate::NetworkId) this node belongs to, each other
    /// member with the generation its current membership was created at and the
    /// addresses that member was last reachable on, and markers for members that
    /// left. Its absence means the node is in no network, and a node does not
    /// create it until it actually has a network.
    pub fn network_path(&self) -> PathBuf {
        self.data_dir.join("network.json")
    }

    /// Create the data directory if it is not there, with mode `0700`.
    ///
    /// Only this user may read it, because it holds the node's secret key.
    /// [`Node::spawn`](crate::Node::spawn) does this itself; a caller that wants to
    /// write something into the directory first, such as the CLI writing its
    /// [`log_path`] before a daemon starts, does it here rather than inventing its own
    /// mode.
    ///
    /// [`log_path`]: Self::log_path
    /// [`Node::spawn`]: crate::Node::spawn
    pub fn create_data_dir(&self) -> Result<()> {
        create_data_dir(&self.data_dir)
    }

    /// Path of the log an auto-started daemon writes to, `<data_dir>/node.log`.
    ///
    /// A node started in the background has no terminal, so its output goes here. It
    /// is appended to, never truncated, and it is where `Error::DaemonFailedToStart`
    /// sends you.
    ///
    /// [`Error::DaemonFailedToStart`]: crate::Error::DaemonFailedToStart
    pub fn log_path(&self) -> PathBuf {
        self.data_dir.join("node.log")
    }

    /// Path of the lock that says which node owns this data directory,
    /// `<data_dir>/node.lock`.
    ///
    /// [`Node::spawn`](crate::Node::spawn) holds it for as long as the node runs, so a
    /// second node in the same directory fails with [`Error::AlreadyRunning`] instead
    /// of sharing one key and one socket. A live node is therefore one that holds this
    /// lock: a [`socket_path`](Self::socket_path) that exists while the lock is free is
    /// only a leftover file.
    ///
    /// [`Error::AlreadyRunning`]: crate::Error::AlreadyRunning
    pub fn lock_path(&self) -> PathBuf {
        self.data_dir.join("node.lock")
    }
}

/// The data directory to use when `NOOS_HOME` is unset.
fn default_data_dir(var: &impl Fn(&str) -> Option<String>) -> Result<PathBuf> {
    if let Some(xdg) = value(var, "XDG_DATA_HOME") {
        return Ok(PathBuf::from(xdg).join("noos"));
    }

    let home = value(var, "HOME").ok_or(Error::MissingDataDir)?;
    // XDG on Linux and the usual app-support folder on macOS.
    let rel: &str = if cfg!(target_os = "macos") {
        "Library/Application Support/noos"
    } else {
        ".local/share/noos"
    };
    Ok(PathBuf::from(home).join(rel))
}

/// A variable's value, with an empty value counting as unset.
fn value(var: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    var(name).filter(|v| !v.is_empty())
}

/// Create `path` and its parents with mode `0700`: no group and no other user may read
/// what is inside.
#[cfg(unix)]
fn create_data_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)
        .map_err(Error::Io)
}

#[cfg(not(unix))]
fn create_data_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).map_err(Error::Io)
}
