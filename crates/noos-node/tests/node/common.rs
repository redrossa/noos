//! Shared helpers for node tests.

use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use iroh::{EndpointAddr, SecretKey, TransportAddr};
use noos_node::{Client, Config, Invite, Network, NetworkId, NetworkMode, Node, NodeId};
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
/// The body is boxed: a test holds several nodes at once, and its future would be too large to
/// move around.
///
/// [`TEST_TIMEOUT`]: crate::common::TEST_TIMEOUT
pub fn bounded<T>(test: impl Future<Output = T>) -> impl Future<Output = T> {
    let test = Box::pin(test);
    async move {
        if let Ok(done) = tokio::time::timeout(TEST_TIMEOUT, test).await {
            done
        } else {
            panic!(
                "hung: nothing happened in {} seconds, so something is waiting on a node that \
                 will never answer",
                TEST_TIMEOUT.as_secs(),
            )
        }
    }
}

/// How long [`until_network`] waits for a node's network to come round.
///
/// Well inside [`TEST_TIMEOUT`], so a node that never gets there fails with what it lists
/// rather than as a hung test.
pub const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a node in [`joined_trio`] waits for one member to take an announcement or a
/// leave.
///
/// The default is 5 seconds, which a test pays in full whenever a member it stopped is told
/// something. A member that is running answers within milliseconds on this machine, so a
/// second is ample for it and cheap for one that is not there.
pub const TRIO_ANNOUNCE_LIMIT: Duration = Duration::from_secs(1);

/// Ask `client`'s node for its network until `settled` says it is what the test waits for,
/// and return it.
///
/// For what a node does on its own, with no command to wait on: the sync it starts with
/// runs in the background, so the only way to see it is to look until it shows. Fails after
/// [`SETTLE_TIMEOUT`], saying `what` and the last network seen.
pub async fn until_network(
    client: &mut Client,
    what: &str,
    settled: impl Fn(&Network) -> bool,
) -> Network {
    let deadline = std::time::Instant::now() + SETTLE_TIMEOUT;

    loop {
        let network = client
            .network()
            .await
            .expect("the node reports its network");
        if settled(&network) {
            return network;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: still not so after {SETTLE_TIMEOUT:?}: {network:?}",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Wait until `client`'s node holds a connection to `node`: the one it dials as it starts.
///
/// A member counts a dial as soon as its hello is answered, a moment before the node holds
/// the connection, so a request sent in between dials again. Waiting for the link the node
/// reports is waiting for the connection to be the one requests reuse.
pub async fn until_held(client: &mut Client, node: NodeId) {
    until_network(
        client,
        "the node holds its start-up connection",
        |network| {
            network
                .member(node)
                .is_some_and(|member| member.connection.is_some())
        },
    )
    .await;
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
        // A search path with no tools: a node reads its hardware as it starts, and the
        // machine's own tools, such as `system_profiler` on macOS, can take seconds. The
        // resources tests give their nodes the tools they want.
        tool_path: Some(dir.path().join("no-tools").into_os_string()),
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
        let TestNode {
            config,
            node,
            _dir: dir,
        } = self;
        node.shutdown().await.expect("shut node down");
        StoppedNode { config, _dir: dir }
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
        let StoppedNode { config, _dir: dir } = self;
        TestNode::spawn_in(config, dir).await
    }

    /// Start it again on the port it was on, for a node started with
    /// [`Config::bind_port`](noos_node::Config::bind_port).
    ///
    /// The node that stopped may still be letting go of its socket for a moment, so a port
    /// still in use is tried again until [`SETTLE_TIMEOUT`] runs out.
    pub async fn start_on_its_port(self) -> TestNode {
        let StoppedNode { config, _dir: dir } = self;
        let deadline = std::time::Instant::now() + SETTLE_TIMEOUT;

        loop {
            match Node::spawn(config.clone()).await {
                Ok(node) => {
                    return TestNode {
                        config,
                        node,
                        _dir: dir,
                    };
                }
                Err(noos_node::Error::Endpoint { .. }) if std::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(err) => panic!("start the node again on its port: {err}"),
            }
        }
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

    let network_id = NetworkId::generate();
    // Each member joined at stamp 1, recorded by the member itself.
    let nodes: Vec<serde_json::Value> = members
        .iter()
        .map(|addr| {
            let id = NodeId::from(addr.id);
            record_entry(addr, Status::Joined, 1, id)
        })
        .collect();
    write_record(&config, 1, Some(network_id), &nodes);

    (config, network_id, dir)
}

/// A config in a fresh data directory whose secret key is already there, so the node's ID
/// is known before it starts. That is what lets a test seed *other* nodes' records with
/// this one before any of them run.
pub fn keyed_config() -> (Config, NodeId, TempDir) {
    let (config, dir) = temp_config();
    std::fs::create_dir_all(&config.data_dir).expect("create the data directory");

    let secret = SecretKey::generate();
    std::fs::write(config.secret_key_path(), secret.to_bytes()).expect("write the secret key");

    (config, NodeId::from(secret.public()), dir)
}

/// The two kinds of change a record entry holds.
#[derive(Debug, Clone, Copy)]
pub enum Status {
    Joined,
    Left,
}

/// One entry of a version 2 record: `addr` learned at `stamp`, and `status` at `stamp`
/// recorded by `by`.
pub fn record_entry(
    addr: &EndpointAddr,
    status: Status,
    stamp: u64,
    by: NodeId,
) -> serde_json::Value {
    let status = match status {
        Status::Joined => "joined",
        Status::Left => "left",
    };
    serde_json::json!({
        "id": addr.id,
        "addr": { "stamp": stamp, "addrs": addr.addrs },
        "change": { "status": status, "stamp": stamp, "by": by.to_string() },
    })
}

/// Write a version 2 record into `config`'s data directory, in the shape `noos-node`
/// writes it, for the node started there next to read.
pub fn write_record(
    config: &Config,
    counter: u64,
    network: Option<NetworkId>,
    nodes: &[serde_json::Value],
) {
    std::fs::create_dir_all(&config.data_dir).expect("create the data directory");
    let record = serde_json::json!({
        "version": 2,
        "counter": counter,
        "network": network.map(|id| id.to_string()),
        "nodes": nodes,
    })
    .to_string();
    std::fs::write(config.network_path(), record).expect("write the record");
}

/// The record a node wrote, as JSON.
pub fn read_record(config: &Config) -> serde_json::Value {
    let text = std::fs::read_to_string(config.network_path()).expect("read the record");
    serde_json::from_str(&text).expect("a JSON record")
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
/// Each waits [`TRIO_ANNOUNCE_LIMIT`] for a member it tells something, so a test that stops
/// one and then leaves or joins does not pay the default 5 seconds for it.
///
/// Returns the nodes and a connected client for each, in the same order.
pub async fn joined_trio() -> (TestNode, TestNode, TestNode, Client, Client, Client) {
    let short = |config: &mut Config| config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
    let a = spawn_changing_config(short).await;
    let b = spawn_changing_config(short).await;
    let c = spawn_changing_config(short).await;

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

/// [`joined_trio`], with the member connections C's join and C's leave are told over already
/// open: B pings A before C joins, so A tells B about C on a connection it holds, and C pings A
/// and B once it has joined, so its leave goes out on connections it holds.
///
/// Within [`TRIO_ANNOUNCE_LIMIT`], a member that has to be dialled first has to finish a
/// handshake, a hello and a sync, with a record write on each side, before it hears the
/// message itself. On a busy machine that takes longer than a second. On a held connection,
/// the message and its answer are all there is to wait for. The pings that open them are
/// bounded by the ping limit instead, the default 10 seconds.
pub async fn connected_trio() -> (TestNode, TestNode, TestNode, Client, Client, Client) {
    let short = |config: &mut Config| config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
    let a = spawn_changing_config(short).await;
    let b = spawn_changing_config(short).await;
    let c = spawn_changing_config(short).await;

    let invite_b = issue(&a).await;
    let mut client_b = b.client().await;
    client_b.join(&invite_b).await.expect("B joins");
    client_b.ping(a.id()).await.expect("B reaches A");

    let invite_c = issue(&a).await;
    let mut client_c = c.client().await;
    client_c.join(&invite_c).await.expect("C joins");
    for member in [a.id(), b.id()] {
        client_c.ping(member).await.expect("C reaches a member");
    }

    let client_a = a.client().await;

    (a, b, c, client_a, client_b, client_c)
}
