//! Shared helpers for node tests.

use std::net::{Ipv4Addr, SocketAddr};

use iroh::{EndpointAddr, TransportAddr};
use noos_node::{Client, Config, Invite, NetworkMode, Node, NodeId};
use tempfile::TempDir;

/// A valid node ID that no test ever runs, for "unknown node" cases.
pub const STRANGER_HEX: &str = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6";

/// A second valid node ID, for comparing IDs.
pub const OTHER_HEX: &str = "1992d53c02cdc04566e5c0edb1ce83305cd550297953a047a445ea3264b54b18";

/// 64 hex characters that are not a valid ed25519 public key.
pub const NOT_A_KEY_HEX: &str = "0000000000000000000000000000000000000000000000000000000000000001";

/// A node ID for a node that is not running in this test.
pub fn stranger() -> NodeId {
    STRANGER_HEX
        .parse()
        .expect("STRANGER_HEX is a valid node id")
}

/// A fixed one-time secret for building invites by hand.
pub const SECRET: [u8; 32] = [0x5a; 32];

/// An invite for `node`, dialable on `addr`, which presents `secret` on join.
pub fn invite_for(node: NodeId, addr: SocketAddr, secret: [u8; 32]) -> Invite {
    let endpoint = EndpointAddr::from_parts(node.into(), [TransportAddr::Ip(addr)]);
    Invite::new(endpoint, secret)
}

/// A sample address an invite can point at.
pub fn sample_addr() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 44300))
}

/// A config in a fresh data directory, with no node running in it.
///
/// The data directory is a subdirectory of the returned [`TempDir`] and is *not*
/// created here: creating it is the node's job, and tests check the mode it uses. The
/// returned [`TempDir`] must be kept alive for as long as the config is used.
pub fn temp_config() -> (Config, TempDir) {
    let dir = tempfile::tempdir().expect("create a temp parent dir");
    let config = Config {
        network: NetworkMode::LocalOnly,
        ..Config::new(dir.path().join("noos"))
    };
    (config, dir)
}

/// A node running in this test process, in its own data directory.
pub struct TestNode {
    /// The config this node was spawned with, also used to connect a [`Client`].
    pub config: Config,
    /// The running node.
    pub node: Node,
    /// Data directory, removed when this is dropped. Declared last so the node
    /// goes away before its own state is deleted.
    _dir: TempDir,
}

impl TestNode {
    /// Spawn a node in a fresh temp data directory.
    ///
    /// Uses [`NetworkMode::LocalOnly`]: no relays, no address lookup, connections
    /// only to addresses the invite carries.
    pub async fn spawn() -> TestNode {
        let (config, dir) = temp_config();
        TestNode::spawn_in(config, dir).await
    }

    /// Spawn a node in a data directory that may already hold its state.
    pub async fn spawn_in(config: Config, dir: TempDir) -> TestNode {
        let node = Node::spawn(config.clone()).await.expect("spawn node");
        TestNode {
            config,
            node,
            _dir: dir,
        }
    }

    /// This node's ID.
    pub fn id(&self) -> NodeId {
        self.node.id()
    }

    /// A client connected to this node's local socket.
    pub async fn client(&self) -> Client {
        Client::connect(&self.config)
            .await
            .expect("connect client to its local node")
    }

    /// Stop this node, keeping its data directory so it can start again.
    ///
    /// This is how a test makes a member *offline*: its node ID stays a member of
    /// every network it joined, but nothing answers it.
    pub async fn stop(self) -> StoppedNode {
        let TestNode { config, node, _dir } = self;
        node.shutdown().await.expect("shut node down");
        StoppedNode { config, _dir }
    }

    /// Stop this node and start it again with the same data directory.
    pub async fn restart(self) -> TestNode {
        self.stop().await.start().await
    }
}

/// A node that shut down cleanly, with its state still on disk.
pub struct StoppedNode {
    /// The config it will start again with: same data directory, same node ID.
    pub config: Config,
    _dir: TempDir,
}

impl StoppedNode {
    /// Start it again in the same data directory.
    ///
    /// The started node owns the directory from here on, so it is what keeps the
    /// state alive.
    pub async fn start(self) -> TestNode {
        let StoppedNode { config, _dir } = self;
        TestNode::spawn_in(config, _dir).await
    }
}

/// Three nodes in one network: A invited B, then A invited C.
///
/// Returns the nodes and a connected client for each, in the same order.
pub async fn joined_trio() -> (TestNode, TestNode, TestNode, Client, Client, Client) {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;
    let c = TestNode::spawn().await;

    let mut client_a = a.client().await;
    let invite = client_a.invite().await.expect("A invites B");
    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins");

    let invite = client_a.invite().await.expect("A invites C");
    let mut client_c = c.client().await;
    client_c.join(&invite).await.expect("C joins");

    (a, b, c, client_a, client_b, client_c)
}
