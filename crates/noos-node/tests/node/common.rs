//! Shared helpers for node tests.

use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use iroh::{EndpointAddr, TransportAddr};
use noos_node::{Client, Config, Invite, NetworkId, NetworkMode, Node, NodeId};
use tempfile::TempDir;

/// How long a test may run before it is hung rather than slow.
///
/// Every test that runs a node wraps its body in [`bounded`], so a node that never answers
/// shows up as a failed test saying so rather than as a test run that never ends.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Await `test`, failing the test if it is still going after [`TEST_TIMEOUT`].
///
/// A test body goes through this whole, not one call at a time: the point is to bound the
/// test, and a call that hangs is not always the one that was waiting for a node.
///
/// Nothing in here is a substitute for the timeouts the node and the client have: those
/// decide what a *request* waits for. This is the backstop for a test waiting on something
/// that will never answer at all.
///
/// [`TEST_TIMEOUT`]: crate::common::TEST_TIMEOUT
pub async fn bounded<T>(test: impl Future<Output = T>) -> T {
    match tokio::time::timeout(TEST_TIMEOUT, test).await {
        Ok(done) => done,
        Err(_) => panic!(
            "hung: nothing happened in {} seconds, so something is waiting on a node that \
             will never answer",
            TEST_TIMEOUT.as_secs(),
        ),
    }
}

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

/// A node running in a fresh data directory, with its own settings changed first.
///
/// This is how a test shortens something that belongs to a node rather than to a request:
/// a code's lifetime ([`Config::invite_ttl`](noos_node::Config::invite_ttl)) or how long a
/// member is waited for ([`Config::announce_timeout`](noos_node::Config::announce_timeout)).
/// Both are the node's, so they are set before it starts, and neither is read from the
/// environment.
pub async fn spawn_changing_config(change: impl FnOnce(&mut Config)) -> TestNode {
    let (mut config, dir) = temp_config();
    change(&mut config);
    TestNode::spawn_in(config, dir).await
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

    /// Where to dial this node over iroh.
    pub fn addr(&self) -> EndpointAddr {
        self.node.addr()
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

/// A data directory whose record already names `members`, so the node started in it is
/// already a member of a network with them.
///
/// The record on disk is what a node reads when it starts, so this is how a test makes a
/// node trust a peer without `join`, which is what would normally create a record.
///
/// It is also how a test makes membership *one-way*: a node that lists a peer which holds
/// no record of it is a state a real network gets into — an announcement that reached one
/// side, a member that left and was not told back — and it is the only way to see what a
/// node does when the member it dials does not list it in return.
pub fn seeded_config(members: &[EndpointAddr]) -> (Config, NetworkId, TempDir) {
    let (config, dir) = temp_config();
    std::fs::create_dir_all(&config.data_dir).expect("create the data directory");

    let network_id = NetworkId::generate();
    let addrs: Vec<String> = members
        .iter()
        .map(|addr| serde_json::to_string(addr).expect("encode a member address"))
        .collect();
    let record = format!(
        r#"{{"version": 1, "network": "{network_id}", "members": [{}]}}"#,
        addrs.join(", "),
    );

    std::fs::write(config.network_path(), record).expect("write the record");

    (config, network_id, dir)
}

/// Ask `node` for a new invite, the way `noos invite` does.
///
/// The node holds the code behind the ticket on its own: it stays valid until the node
/// issues a newer one, is joined with it, or lets it expire, and the connection this was
/// asked over has nothing to do with that.
pub async fn issue(node: &TestNode) -> Invite {
    let mut client = node.client().await;
    client.invite().await.expect("issue an invite")
}

/// Three nodes in one network: A invited B, then A invited C.
///
/// Returns the nodes and a connected client for each, in the same order.
pub async fn joined_trio() -> (TestNode, TestNode, TestNode, Client, Client, Client) {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;
    let c = TestNode::spawn().await;

    // A invites both: each join redeems the code in the slot before the next invite
    // replaces it.
    let invite_b = issue(&a).await;
    let mut client_b = b.client().await;
    client_b.join(&invite_b).await.expect("B joins");

    let invite_c = issue(&a).await;
    let mut client_c = c.client().await;
    client_c.join(&invite_c).await.expect("C joins");

    let client_a = a.client().await;

    (a, b, c, client_a, client_b, client_c)
}
