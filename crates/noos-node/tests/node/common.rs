use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use iroh::{EndpointAddr, SecretKey, TransportAddr};
use noos_node::{Client, Config, Invite, Network, NetworkId, NetworkMode, Node, NodeId};
use tempfile::TempDir;

pub const TEST_TIMEOUT: Duration = Duration::from_secs(30);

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

pub const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);

pub const TRIO_ANNOUNCE_LIMIT: Duration = Duration::from_secs(1);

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

pub fn assert_not_member(err: &noos_node::Error, expected: NodeId) {
    match err {
        noos_node::Error::NotMember { node } => assert_eq!(*node, expected),
        other => panic!("expected NotMember for {expected}, got {other:?}"),
    }
}

pub fn member_ids(network: &Network) -> Vec<NodeId> {
    network.members.iter().map(|member| member.node).collect()
}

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

pub const STRANGER_HEX: &str = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6";

pub const OTHER_HEX: &str = "1992d53c02cdc04566e5c0edb1ce83305cd550297953a047a445ea3264b54b18";

pub const NOT_A_KEY_HEX: &str = "0000000000000000000000000000000000000000000000000000000000000001";

pub fn stranger() -> NodeId {
    STRANGER_HEX
        .parse()
        .expect("STRANGER_HEX is a valid node id")
}

pub const SECRET: [u8; 32] = [0x5a; 32];

pub fn invite_for(node: NodeId, addr: SocketAddr, secret: [u8; 32]) -> Invite {
    let endpoint = EndpointAddr::from_parts(node.into(), [TransportAddr::Ip(addr)]);
    Invite::new(endpoint, secret)
}

pub fn sample_addr() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 44300))
}

pub fn temp_config() -> (Config, TempDir) {
    let dir = tempfile::tempdir().expect("create a temp parent dir");
    let config = Config {
        network: NetworkMode::LocalOnly,
        tool_path: Some(dir.path().join("no-tools").into_os_string()),
        ..Config::new(dir.path().join("noos"))
    };
    (config, dir)
}

pub async fn spawn_changing_config(change: impl FnOnce(&mut Config)) -> TestNode {
    let (mut config, dir) = temp_config();
    change(&mut config);
    TestNode::spawn_in(config, dir).await
}

pub struct TestNode {
    pub config: Config,
    pub node: Node,
    _dir: TempDir,
}

impl TestNode {
    pub async fn spawn() -> TestNode {
        let (config, dir) = temp_config();
        TestNode::spawn_in(config, dir).await
    }

    pub async fn spawn_in(config: Config, dir: TempDir) -> TestNode {
        let node = Node::spawn(config.clone()).await.expect("spawn node");
        TestNode {
            config,
            node,
            _dir: dir,
        }
    }

    pub fn id(&self) -> NodeId {
        self.node.id()
    }

    pub fn addr(&self) -> EndpointAddr {
        self.node.addr()
    }

    pub async fn client(&self) -> Client {
        Client::connect(&self.config)
            .await
            .expect("connect client to its local node")
    }

    pub async fn network(&self) -> Network {
        self.client()
            .await
            .network()
            .await
            .expect("the node reports its network")
    }

    pub async fn stop(self) -> StoppedNode {
        let TestNode {
            config,
            node,
            _dir: dir,
        } = self;
        node.shutdown().await.expect("shut node down");
        StoppedNode { config, _dir: dir }
    }

    pub async fn restart(self) -> TestNode {
        self.stop().await.start().await
    }
}

pub struct StoppedNode {
    pub config: Config,
    _dir: TempDir,
}

impl StoppedNode {
    pub async fn start(self) -> TestNode {
        let StoppedNode { config, _dir: dir } = self;
        TestNode::spawn_in(config, dir).await
    }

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

pub fn seeded_config(members: &[EndpointAddr]) -> (Config, NetworkId, TempDir) {
    let (config, dir) = temp_config();

    let network_id = NetworkId::generate();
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

pub async fn seeded_node(members: &[EndpointAddr]) -> (TestNode, NetworkId) {
    seeded_node_with(members, |_| {}).await
}

pub async fn seeded_node_with(
    members: &[EndpointAddr],
    change: impl FnOnce(&mut Config),
) -> (TestNode, NetworkId) {
    let (mut config, network, dir) = seeded_config(members);
    change(&mut config);
    (TestNode::spawn_in(config, dir).await, network)
}

pub fn keyed_config() -> (Config, NodeId, TempDir) {
    let (config, dir) = temp_config();
    std::fs::create_dir_all(&config.data_dir).expect("create the data directory");

    let secret = SecretKey::generate();
    std::fs::write(config.secret_key_path(), secret.to_bytes()).expect("write the secret key");

    (config, NodeId::from(secret.public()), dir)
}

#[derive(Debug, Clone, Copy)]
pub enum Status {
    Joined,
    Left,
}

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

pub fn read_record(config: &Config) -> serde_json::Value {
    let text = std::fs::read_to_string(config.network_path()).expect("read the record");
    serde_json::from_str(&text).expect("a JSON record")
}

pub async fn issue(node: &TestNode) -> Invite {
    let mut client = node.client().await;
    client.invite().await.expect("issue an invite")
}

pub async fn join(joiner: &TestNode, inviter: &TestNode) {
    let invite = issue(inviter).await;
    joiner
        .client()
        .await
        .join(&invite)
        .await
        .expect("join the inviter's network");
}

pub async fn join_with(invite: &Invite) -> (TestNode, Client) {
    let node = TestNode::spawn().await;
    let mut client = node.client().await;
    client.join(invite).await.expect("join on the invite");
    (node, client)
}

pub async fn pair_joined() -> (TestNode, TestNode, Client, Client) {
    pair_joined_with(|_| {}).await
}

pub async fn pair_joined_with(
    change: impl FnOnce(&mut Config),
) -> (TestNode, TestNode, Client, Client) {
    let a = spawn_changing_config(change).await;
    let b = TestNode::spawn().await;

    let invite = issue(&a).await;
    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins A");

    let client_a = a.client().await;
    (a, b, client_a, client_b)
}

pub fn entry_for(record: &serde_json::Value, node: NodeId) -> &serde_json::Value {
    record["nodes"]
        .as_array()
        .expect("a node list")
        .iter()
        .find(|entry| entry["id"].as_str() == Some(node.to_string().as_str()))
        .unwrap_or_else(|| panic!("no entry for {node}: {record}"))
}

pub async fn a_reaches_the_old_member(on_a: &mut Client, old: &TestNode) {
    let network = on_a.network().await.expect("A's network");
    assert!(network.is_member(old.id()), "{network:?}");
    on_a.ping(old.id()).await.expect("A pings the old member");
}

pub async fn network_name_of(node: &TestNode) -> Option<String> {
    node.client()
        .await
        .network_name()
        .await
        .expect("the node says its network's name")
        .map(|name| name.as_str().to_owned())
}

pub async fn set_network_name(node: &TestNode, text: Option<&str>) {
    let name: Option<noos_node::NetworkName> =
        text.map(|text| text.parse().expect("a valid network name"));
    node.client()
        .await
        .set_network_name(name.as_ref())
        .await
        .expect("the node takes its network's name");
}

pub async fn until_network_named_by(
    node: &TestNode,
    what: &str,
    expected: Option<&str>,
    deadline: std::time::Instant,
) {
    let mut client = node.client().await;
    loop {
        let known = client
            .network_name()
            .await
            .expect("the node says its network's name")
            .map(|name| name.as_str().to_owned());
        let late = std::time::Instant::now() > deadline;
        if known.as_deref() == expected {
            assert!(
                !late,
                "{what}: the node learned {expected:?} past the deadline"
            );
            return;
        }
        assert!(
            !late,
            "{what}: by the deadline the node has {known:?}, not {expected:?}",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn joined_trio() -> (TestNode, TestNode, TestNode, Client, Client, Client) {
    trio(false).await
}

pub async fn connected_trio() -> (TestNode, TestNode, TestNode, Client, Client, Client) {
    trio(true).await
}

async fn trio(connect: bool) -> (TestNode, TestNode, TestNode, Client, Client, Client) {
    let short = |config: &mut Config| config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
    let a = spawn_changing_config(short).await;
    let b = spawn_changing_config(short).await;
    let c = spawn_changing_config(short).await;

    let invite_b = issue(&a).await;
    let mut client_b = b.client().await;
    client_b.join(&invite_b).await.expect("B joins");
    if connect {
        client_b.ping(a.id()).await.expect("B reaches A");
    }

    let invite_c = issue(&a).await;
    let mut client_c = c.client().await;
    client_c.join(&invite_c).await.expect("C joins");
    if connect {
        for member in [a.id(), b.id()] {
            client_c.ping(member).await.expect("C reaches a member");
        }
    }

    let client_a = a.client().await;

    (a, b, c, client_a, client_b, client_c)
}
