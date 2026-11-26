//! Where a node keeps its state and how it reaches other nodes.

use std::path::PathBuf;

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
/// The CLI finds its local node through the same `Config` the daemon was started
/// with, so both agree on where the state and the socket live.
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

    /// Path of this node's ed25519 secret key, `<data_dir>/secret.key`.
    ///
    /// Written with mode `0600` (owner read/write only) so no other user on the
    /// machine can read it. Its absence means the node has not run yet.
    pub fn secret_key_path(&self) -> PathBuf {
        self.data_dir.join("secret.key")
    }

    /// Path of this node's network record, `<data_dir>/net.json`.
    ///
    /// It holds the [`NetworkId`](crate::NetworkId) this node belongs to, each other
    /// member with the generation its current membership was created at and the
    /// addresses that member was last reachable on, and markers for members that
    /// left. Its absence means the node is in no network.
    pub fn net_path(&self) -> PathBuf {
        self.data_dir.join("net.json")
    }
}
