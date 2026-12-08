//! Who may open a protocol on a node, and what a member may tell it.
//!
//! A joiner is not a member yet, so it has to reach the node it was invited to without
//! being one. Everything else a node answers over iroh must come from a member: an "X
//! joined" from a stranger would otherwise add whoever sent it to the network it was
//! talking about. So a node offers two protocols, and most of these tests dial both from
//! an endpoint that is not a member.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, SecretKey,
    endpoint::{ConnectError, Connection, ConnectionError, PortmapperConfig, presets},
    protocol::{AcceptError, ProtocolHandler, Router},
};
use noos_node::{Error, NetworkId, NodeId, Route};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::common::{
    Status, TestNode, bounded, issue, read_record, record_entry, seeded_config,
    spawn_changing_config, temp_config, until_held, write_record,
};

/// The ALPN a joiner dials, spelled out here rather than read from the crate: it is the
/// name another implementation dials, so renaming it has to be a decision.
const JOIN_ALPN: &[u8] = b"noos/join/2";

/// The ALPN only a member of this node's network may dial.
const MEMBER_ALPN: &[u8] = b"noos/member/2";

/// An ALPN no noos node speaks.
const UNKNOWN_ALPN: &[u8] = b"noos/nope/1";

/// How long a node running in these tests may wait for one member to take an
/// announcement.
const ANNOUNCE_LIMIT: Duration = Duration::from_millis(200);

/// How long a node running in these tests may take over a join, which is its own
/// [`Config::join_limit`](noos_node::Config::join_limit) rather than a limit on one message.
const JOIN_LIMIT: Duration = Duration::from_millis(200);

/// How many bytes a ping nonce is.
///
/// Part of the wire format, like the order of the variants below: a node and a member have
/// to agree on how long the thing they echo back is.
const NONCE_LEN: usize = 16;

/// How long a node running in these tests may take over a ping, which is its own
/// [`Config::ping_limit`](noos_node::Config::ping_limit) rather than a limit on one message.
const PING_LIMIT: Duration = Duration::from_millis(200);

/// How long a node running in these tests holds a member connection nobody is using.
///
/// Same reason as the other limits here: the default is a person's scale, not a test's.
const IDLE: Duration = Duration::from_millis(300);

/// The messages on the member protocol, spelled out here for the same reason: the order
/// of the variants is part of the encoding, so this is the wire format, not a copy of
/// the crate's types.
#[derive(Debug, Serialize, Deserialize)]
enum MemberWire {
    /// "This is the latest change for this node": a join, as a member tells the others.
    Announce { entry: EntryWire },
    /// "I stored it."
    Ack,
    /// "Are you there? Answer with this nonce."
    Ping { nonce: [u8; NONCE_LEN] },
    /// "I am, and I am answering *that* ping."
    Pong { nonce: [u8; NONCE_LEN] },
    /// What the dialler sends first on a new connection: the network it claims, and its
    /// counter.
    Hello { network: [u8; 16], counter: u64 },
    /// "Same network": the answerer's own claim and counter. A sync follows.
    Welcome { network: [u8; 16], counter: u64 },
    /// "I am not in your network", and nothing about which network it is in, if any.
    NotInNetwork { counter: u64 },
    /// One side's whole state: its counter and every entry it holds, removal markers
    /// included, and the address it is on now, stamped with that counter.
    Sync {
        counter: u64,
        entries: Vec<EntryWire>,
        addr: EndpointAddr,
    },
    /// "I am leaving": the sender's own leave, stamped and recorded by the sender.
    Leaving { change: ChangeWire },
}

/// The messages on the join protocol, spelled out the same way.
#[derive(Debug, Serialize, Deserialize)]
enum JoinWire {
    /// What the dialler sends first: the secret its invite carried, its own address, and
    /// its counter.
    Offer {
        secret: [u8; 32],
        joiner: EndpointAddr,
        counter: u64,
    },
    /// The network the dialler is now in, and the inviter's whole state: its counter and
    /// every entry it holds, removal markers included, plus one for the inviter itself.
    Accepted {
        network: [u8; 16],
        counter: u64,
        entries: Vec<EntryWire>,
    },
    /// No network, and why.
    Rejected { reason: String },
}

/// One node's entry as it travels: the node is the address's ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct EntryWire {
    /// The node, and where it was last known to be dialable.
    addr: EndpointAddr,
    /// When that address was learned.
    addr_stamp: u64,
    /// Its latest join or leave.
    change: ChangeWire,
}

/// A join or leave, with its stamp and the node that recorded it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChangeWire {
    stamp: u64,
    by: EndpointId,
    status: StatusWire,
}

/// Whether a change is a join or a leave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum StatusWire {
    Joined,
    Left,
}

/// `addr` joined at `stamp`, as `by` recorded it.
fn joined(addr: &EndpointAddr, stamp: u64, by: NodeId) -> EntryWire {
    EntryWire {
        addr: addr.clone(),
        addr_stamp: stamp,
        change: ChangeWire {
            stamp,
            by: by.into(),
            status: StatusWire::Joined,
        },
    }
}

/// A node lets a stranger dial `noos/member/2`, and turns it away, with a reason the
/// dialler can read, once the stranger claims the node's own network.
#[tokio::test(flavor = "multi_thread")]
async fn only_members_may_open_the_member_protocol() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let stranger = Peer::bind().await;

        // The dial itself succeeds: the ALPN is offered, and who is calling is established
        // by the handshake. The hello says which network the caller claims.
        let connection = stranger
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a node offers the member protocol to anyone who asks");
        let _streams = hello(&connection, network, 0).await;

        let reason = refusal(&connection).await;
        assert!(
            reason.contains("not a member"),
            "refused for a reason a stranger can act on, got {reason:?}"
        );

        stranger.close().await;
    })
    .await
}

/// A stranger that claims the node's network is refused before its state is read: a sync
/// is for members only.
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_cannot_sync() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let stranger = Peer::bind().await;
        let pushed = Peer::bind().await;

        let connection = stranger
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a node offers the member protocol to anyone who asks");
        let (mut send, _recv) = hello(&connection, network, 0).await;
        // Sent without waiting for a welcome, the way a stranger that does not care would.
        let sync = MemberWire::Sync {
            counter: 0,
            entries: vec![joined(&pushed.addr(), 2, stranger.id())],
            addr: stranger.addr(),
        };
        write_frame(&mut send, &sync).await.ok();
        let _ = send.finish();

        let reason = refusal(&connection).await;
        assert!(reason.contains("not a member"), "{reason:?}");

        let network = node
            .client()
            .await
            .network()
            .await
            .expect("the node reports its network");
        assert_eq!(
            network.members.iter().map(|m| m.node).collect::<Vec<_>>(),
            vec![member.id()],
            "nothing the stranger sent was merged: {network:?}",
        );

        stranger.close().await;
        pushed.close().await;
        member.close().await;
    })
    .await
}

/// A node not in the network a dialler claims says so, with its counter and nothing else,
/// and merges nothing the dialler sends: lists for different networks are never merged,
/// even from a node it lists as a member.
///
/// The counter it answers with is above the dialler's and its own, and it is kept: the
/// dialler records this node's leave at that stamp, and this node's later stamps have to
/// be above it.
#[tokio::test(flavor = "multi_thread")]
async fn a_hello_for_another_network_is_answered_not_in_your_network() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let pushed = Peer::bind().await;

        let connection = member
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a node offers the member protocol to anyone who asks");
        let (mut send, mut recv) = hello(&connection, NetworkId::generate(), 7).await;

        let answer = read_frame(&mut recv).await;
        let MemberWire::NotInNetwork { counter } = answer else {
            panic!("a hello for another network was answered with {answer:?}");
        };
        assert!(counter > 7, "above the dialler's counter: {counter}");

        // Pushed anyway, and not merged.
        let sync = MemberWire::Sync {
            counter: 0,
            entries: vec![joined(&pushed.addr(), 2, member.id())],
            addr: member.addr(),
        };
        write_frame(&mut send, &sync).await.ok();
        let _ = send.finish();
        member.close_connection(&connection).await;

        let own = node
            .client()
            .await
            .network()
            .await
            .expect("the node reports its network");
        assert_eq!(own.network, Some(network), "still its own network");
        assert_eq!(
            own.members.iter().map(|m| m.node).collect::<Vec<_>>(),
            vec![member.id()],
            "nothing from another network was merged: {own:?}",
        );
        assert_eq!(
            read_record(&node.config)["counter"].as_u64(),
            Some(counter),
            "the counter it answered with is the one it keeps",
        );

        member.close().await;
        pushed.close().await;
    })
    .await
}

/// A member's new connection starts with a sync, and the node has merged the member's state
/// before it answers with its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_syncs_before_anything_else_on_a_new_connection() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let other = Peer::bind().await;

        let connection = member
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a member of this node's network is let in");
        let answer = greet(
            &connection,
            network,
            vec![joined(&other.addr(), 4, member.id())],
        )
        .await;

        let MemberWire::Sync {
            counter, entries, ..
        } = answer
        else {
            panic!("a sync was answered with {answer:?}");
        };
        assert!(counter >= 4, "past every stamp it merged: {counter}");
        assert!(
            entries
                .iter()
                .any(|entry| NodeId::from(entry.addr.id) == member.id()
                    && entry.change.status == StatusWire::Joined),
            "its whole state, the member's own entry included: {entries:?}",
        );

        let own = node
            .client()
            .await
            .network()
            .await
            .expect("the node reports its network");
        assert!(
            own.is_member(other.id()),
            "merged by the time it answered: {own:?}"
        );

        member.close().await;
        other.close().await;
    })
    .await
}

/// A node's sync carries the address it is on now, so the member it syncs with can dial it
/// there, whatever address that member had for it before.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_carries_the_senders_own_address() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;

        let connection = member
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a member of this node's network is let in");
        let answer = greet(&connection, network, Vec::new()).await;

        let MemberWire::Sync { addr, .. } = answer else {
            panic!("a sync was answered with {answer:?}");
        };
        assert_eq!(addr, node.addr(), "the address the node is on");

        member.close().await;
    })
    .await
}

/// A member's own address in its sync replaces the one a node had for it, stamped with the
/// counter the sync carried: the member is the one that knows where it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_members_own_address_in_its_sync_replaces_an_older_one() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[stale(member.id())]);
        let node = TestNode::spawn_in(config, dir).await;

        let connection = member
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a member of this node's network is let in");
        let answer = greet_with(&connection, network, 5, Vec::new(), member.addr()).await;
        assert!(matches!(answer, MemberWire::Sync { .. }), "{answer:?}");

        let record = read_record(&node.config);
        let addr = &record["nodes"][0]["addr"];
        assert_eq!(
            addr["addrs"],
            serde_json::to_value(&member.addr().addrs).expect("addresses as JSON"),
            "{record}",
        );
        assert_eq!(addr["stamp"].as_u64(), Some(5), "{record}");

        member.close().await;
    })
    .await
}

/// An address in a sync is taken only as the sender's own: one naming another node is
/// ignored, and adds nothing, so a member cannot move or invent somebody else.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_in_a_sync_for_another_node_is_ignored() {
    bounded(async {
        let member = Peer::bind().await;
        let other = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[stale(member.id()), stale(other.id())]);
        let node = TestNode::spawn_in(config, dir).await;
        let before = sorted_record(&node.config);

        let connection = member
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a member of this node's network is let in");
        let answer = greet_with(&connection, network, 0, Vec::new(), other.addr()).await;
        assert!(matches!(answer, MemberWire::Sync { .. }), "{answer:?}");

        assert_eq!(
            sorted_record(&node.config)["nodes"],
            before["nodes"],
            "nobody's address moved"
        );

        member.close().await;
        other.close().await;
    })
    .await
}

/// `node` on an address nothing answers on.
fn stale(node: NodeId) -> EndpointAddr {
    EndpointAddr::from_parts(
        EndpointId::from(node),
        [iroh::TransportAddr::Ip(std::net::SocketAddr::from((
            std::net::Ipv4Addr::LOCALHOST,
            9,
        )))],
    )
}

/// A node part-way through a join answers a member's hello with a refusal and no stamp,
/// rather than "not in your network".
///
/// Its offer has gone, with its counter, and the inviter stamps the join above that counter.
/// A "not in your network" now would be stamped above the counter too, so it could beat the
/// join: B, say, restarting and dialling C while C joins through B, records C's leave above
/// C's new join, and then tells the rest of the network. Once the join is over, a hello is
/// answered as usual.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_part_way_through_a_join_refuses_a_hello_without_a_stamp() {
    bounded(async {
        let offered = Arc::new(tokio::sync::Notify::new());
        let answer = Arc::new(tokio::sync::Notify::new());
        let inviter = Peer::bind_with(
            JOIN_ALPN,
            HeldInviter {
                offered: Arc::clone(&offered),
                answer: Arc::clone(&answer),
            },
        )
        .await;
        let joiner = TestNode::spawn().await;
        let member = Peer::bind().await;

        let invite = noos_node::Invite::new(inviter.addr(), [1; 32]);
        let mut client = joiner.client().await;
        let joining = tokio::spawn(async move { client.join(&invite).await });
        offered.notified().await;

        let connection = member
            .dial(joiner.addr(), MEMBER_ALPN)
            .await
            .expect("a node offers the member protocol to anyone who asks");
        let (_send, mut recv) = hello(&connection, NetworkId::generate(), 50).await;
        let read = recv.read_to_end(1 << 16).await;
        assert!(read.is_err(), "answered rather than refused: {read:?}");
        let reason = match connection.closed().await {
            ConnectionError::ApplicationClosed(close) => {
                String::from_utf8_lossy(close.reason.as_ref()).into_owned()
            }
            other => panic!("closed with {other:?}, not an application close"),
        };
        assert!(reason.contains("joining"), "{reason:?}");
        assert!(
            !joiner.config.network_path().exists(),
            "no stamp was given, so nothing was written"
        );

        answer.notify_one();
        let joined = joining.await.expect("the join task");
        assert!(matches!(joined, Err(Error::Rejected { .. })), "{joined:?}");

        let connection = member
            .dial(joiner.addr(), MEMBER_ALPN)
            .await
            .expect("a node offers the member protocol to anyone who asks");
        let (_send, mut recv) = hello(&connection, NetworkId::generate(), 50).await;
        let answer = read_frame(&mut recv).await;
        assert!(
            matches!(answer, MemberWire::NotInNetwork { counter } if counter > 50),
            "with the join over, the usual answer: {answer:?}",
        );

        member.close().await;
        inviter.close().await;
    })
    .await
}

/// A member connection that starts with anything but a hello is closed unanswered: nothing
/// is used before the sync.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_connection_that_does_not_start_with_a_hello_is_closed() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, _network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;

        let connection = member
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a member of this node's network is let in");
        let (mut send, _recv) = connection.open_bi().await.expect("open a stream");
        write_frame(
            &mut send,
            &MemberWire::Ping {
                nonce: [0x33; NONCE_LEN],
            },
        )
        .await
        .expect("send a ping");
        send.finish().expect("finish the stream");

        let reason = refusal(&connection).await;
        assert!(reason.contains("hello"), "{reason:?}");

        member.close().await;
    })
    .await
}

/// A member that answers for a different network is not merged, whatever it sends.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_for_another_network_is_not_merged() {
    bounded(async {
        let pushed = Peer::bind().await;
        let handler = OtherNetworkMember {
            entries: vec![joined(&pushed.addr(), 2, pushed.id())],
        };
        let member = Peer::bind_member(handler).await;
        let (mut config, _network, dir) = seeded_config(&[member.addr()]);
        config.ping_limit = PING_LIMIT;
        let node = TestNode::spawn_in(config, dir).await;

        let mut client = node.client().await;
        client
            .ping(member.id())
            .await
            .expect_err("a member that answers for another network is not an answer");

        let own = client
            .network()
            .await
            .expect("the node reports its network");
        assert!(
            !own.is_member(pushed.id()),
            "a list for another network was merged: {own:?}"
        );

        member.close().await;
        pushed.close().await;
    })
    .await
}

/// A stranger that pushes an announcement anyway changes nothing: the node decides who
/// may talk to it before it reads a single byte of what they say.
#[tokio::test(flavor = "multi_thread")]
async fn an_announcement_from_a_stranger_changes_nothing() {
    bounded(async {
        let node = TestNode::spawn().await;
        let stranger = Peer::bind().await;
        let announced = Peer::bind().await;

        let connection = stranger
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a node offers the member protocol to anyone who asks");

        // The node has usually closed the connection by now, which is the same answer as
        // refusing the message. Either way the node never reads it.
        if let Ok((mut send, _recv)) = connection.open_bi().await {
            write_frame(
                &mut send,
                &MemberWire::Announce {
                    entry: joined(&announced.addr(), 2, stranger.id()),
                },
            )
            .await
            .ok();
            let _ = send.finish();
        }
        let _ = refusal(&connection).await;

        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node still answers its own commands");
        assert!(network.members.is_empty(), "nothing was added: {network:?}");
        assert_eq!(network.network, None, "and no network was made");
        assert!(
            !node.config.network_path().exists(),
            "{} was not created",
            node.config.network_path().display()
        );

        stranger.close().await;
        announced.close().await;
    })
    .await
}

/// A member's announcement adds the node it names, to the node's memory and to its
/// record, before it answers the announcement.
#[tokio::test(flavor = "multi_thread")]
async fn an_announcement_from_a_member_adds_the_node_it_names() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network_id, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let joiner = Peer::bind().await;

        let connection = member_dial(&member, &node, network_id).await;
        announce(&connection, joined(&joiner.addr(), 2, member.id())).await;

        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node reports its network");

        assert_eq!(
            network.network,
            Some(network_id),
            "the announcement did not start a second network"
        );
        let members: Vec<NodeId> = network.members.iter().map(|member| member.node).collect();
        assert_eq!(members.len(), 2, "both members are listed: {network:?}");
        assert!(
            members.contains(&member.id()) && members.contains(&joiner.id()),
            "the announcer and the node it announced: {members:?}"
        );
        // What an announcement decides is who is a member. It says nothing about reachability:
        // the node it announced has no link, because nobody has dialled it — while the announcer
        // does, because this node is answering it on that very connection.
        assert_eq!(
            network
                .member(joiner.id())
                .expect("the node that was announced")
                .connection,
            None,
            "an announcement adds a member, not a link to it: {network:?}",
        );
        assert_eq!(
            network
                .member(member.id())
                .expect("the announcer")
                .connection,
            Some(Route::Direct),
            "the connection the announcement arrived on is one this node now holds: {network:?}",
        );

        // The announcement is kept: a node that restarts still lists the node it was told
        // about.
        let record = std::fs::read_to_string(node.config.network_path())
            .expect("the announcement was written to the record");
        assert!(
            record.contains(&joiner.id().to_string()),
            "{} must name the announced node: {record}",
            node.config.network_path().display(),
        );

        member.close().await;
        joiner.close().await;
    })
    .await
}

/// An announcement carries the stamp its join was given, and a receiver holding a newer
/// leave for that node keeps the leave.
///
/// The problem: X joined at 3 and left at 5, and this node heard the leave. The
/// announcement of the join was slow, and arrives now. Stamped on arrival, it would be
/// the newest thing this node knows about X, and X would be back. Carrying its own stamp,
/// it is older than the leave, and changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_older_announcement_does_not_re_add_a_node_that_left() {
    bounded(async {
        let member = Peer::bind().await;
        let gone = EndpointAddr::new(SecretKey::generate().public());

        let (config, dir) = temp_config();
        let network_id = NetworkId::generate();
        write_record(
            &config,
            5,
            Some(network_id),
            &[
                record_entry(&member.addr(), Status::Joined, 1, member.id()),
                record_entry(&gone, Status::Left, 5, NodeId::from(gone.id)),
            ],
        );
        let node = TestNode::spawn_in(config, dir).await;

        let connection = member_dial(&member, &node, network_id).await;
        announce(&connection, joined(&gone, 3, member.id())).await;

        let network = node
            .client()
            .await
            .network()
            .await
            .expect("the node reports its network");
        assert!(
            !network.is_member(NodeId::from(gone.id)),
            "the older join did not undo the leave: {network:?}",
        );

        let record = read_record(&node.config);
        let entry = record["nodes"]
            .as_array()
            .expect("a node list")
            .iter()
            .find(|entry| entry["id"].as_str() == Some(NodeId::from(gone.id).to_string().as_str()))
            .unwrap_or_else(|| panic!("the removal marker is kept: {record}"));
        assert_eq!(entry["change"]["status"].as_str(), Some("left"), "{record}");
        assert_eq!(entry["change"]["stamp"].as_u64(), Some(5), "{record}");

        member.close().await;
    })
    .await
}

/// A member saying it is leaving is recorded as having left, with the stamp it sent, and
/// acknowledged only once that is written down. The address the node had for it is kept
/// with the marker.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_says_it_is_leaving_is_recorded_as_left() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network_id, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;

        let connection = member_dial(&member, &node, network_id).await;
        let reply = leaving(&connection, 9, member.id(), StatusWire::Left).await;
        assert!(matches!(reply, Some(MemberWire::Ack)), "{reply:?}");

        let network = node.client().await.network().await.expect("network");
        assert!(!network.is_member(member.id()), "{network:?}");

        let record = read_record(&node.config);
        let entry = &record["nodes"][0];
        assert_eq!(entry["change"]["status"].as_str(), Some("left"), "{record}");
        assert_eq!(entry["change"]["stamp"].as_u64(), Some(9), "{record}");
        assert_eq!(
            entry["change"]["by"].as_str(),
            Some(member.id().to_string().as_str()),
            "{record}"
        );
        assert!(
            !entry["addr"]["addrs"].as_array().expect("addrs").is_empty(),
            "the address is kept with the marker: {record}"
        );
        assert_eq!(record["counter"].as_u64(), Some(9), "{record}");

        member.close().await;
    })
    .await
}

/// A leave is only the sender's to say: a `Leaving` recorded by another node, or one that
/// is not a leave at all, is not stored and not acknowledged.
#[tokio::test(flavor = "multi_thread")]
async fn a_leaving_that_is_not_the_senders_own_leave_changes_nothing() {
    bounded(async {
        let member = Peer::bind().await;
        let other = Peer::bind().await;
        let (config, network_id, dir) = seeded_config(&[member.addr(), other.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let connection = member_dial(&member, &node, network_id).await;
        // After the dial: its sync is not what this test is about.
        let before = sorted_record(&node.config);

        let reply = leaving(&connection, 9, other.id(), StatusWire::Left).await;
        assert!(reply.is_none(), "not acknowledged: {reply:?}");
        let reply = leaving(&connection, 9, member.id(), StatusWire::Joined).await;
        assert!(reply.is_none(), "not acknowledged: {reply:?}");

        assert_eq!(sorted_record(&node.config), before, "nothing changed");

        member.close().await;
        other.close().await;
    })
    .await
}

/// An announcement is kept with the stamp it came with, and the receiver's counter moves
/// past it, so the receiver's next change is stamped above it.
#[tokio::test(flavor = "multi_thread")]
async fn an_announcement_keeps_its_stamp_and_moves_the_counter_past_it() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network_id, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let joiner = Peer::bind().await;

        let connection = member_dial(&member, &node, network_id).await;
        announce(&connection, joined(&joiner.addr(), 9, member.id())).await;

        let record = read_record(&node.config);
        let entry = record["nodes"]
            .as_array()
            .expect("a node list")
            .iter()
            .find(|entry| entry["id"].as_str() == Some(joiner.id().to_string().as_str()))
            .unwrap_or_else(|| panic!("the announced node is listed: {record}"));
        assert_eq!(entry["change"]["stamp"].as_u64(), Some(9), "{record}");
        assert_eq!(
            entry["change"]["by"].as_str(),
            Some(member.id().to_string().as_str()),
            "recorded by the node that made the change, not the one it was told to: {record}",
        );
        assert_eq!(record["counter"].as_u64(), Some(9), "{record}");

        member.close().await;
        joiner.close().await;
    })
    .await
}

/// A member list holds the *other* members, so an announcement naming this node itself
/// is dropped rather than making a node list itself as a member.
#[tokio::test(flavor = "multi_thread")]
async fn an_announcement_naming_this_node_is_dropped() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network_id, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;

        let connection = member_dial(&member, &node, network_id).await;
        announce(&connection, joined(&node.addr(), 2, member.id())).await;

        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node reports its network");
        let members: Vec<NodeId> = network.members.iter().map(|member| member.node).collect();
        assert_eq!(
            members,
            [member.id()],
            "the node still lists only the other member"
        );

        member.close().await;
    })
    .await
}

/// A joiner is not a member yet, so `noos/join/2` answers it without asking whether it
/// belongs: the only thing it checks is the code. A stranger holding a valid code is
/// admitted, and becomes a member.
#[tokio::test(flavor = "multi_thread")]
async fn the_join_protocol_does_not_ask_whether_the_dialler_is_a_member() {
    bounded(async {
        let node = TestNode::spawn().await;
        let stranger = Peer::bind().await;
        let invite = issue(&node).await;

        let answer = offer(&stranger, &node, *invite.secret(), stranger.addr()).await;

        let JoinWire::Accepted {
            network, entries, ..
        } = answer
        else {
            panic!("a stranger with a valid code was not admitted: {answer:?}");
        };

        let mut client = node.client().await;
        let own = client
            .network()
            .await
            .expect("the node reports its network");
        assert_eq!(
            own.network,
            Some(NetworkId::from_bytes(network)),
            "the node made a network out of the join"
        );
        assert_eq!(
            own.members.iter().map(|m| m.node).collect::<Vec<_>>(),
            vec![stranger.id()],
            "the dialler became a member: {own:?}"
        );

        // The answer is the inviter's state: the dialler's own join, which is all this node
        // had, and the inviter itself, which is the one member the joiner can certainly dial.
        let mut members: Vec<NodeId> = entries
            .iter()
            .filter(|entry| entry.change.status == StatusWire::Joined)
            .map(|entry| NodeId::from(entry.addr.id))
            .collect();
        let mut expected = vec![node.id(), stranger.id()];
        members.sort();
        expected.sort();
        assert_eq!(
            members, expected,
            "a node with no network answers with the join and itself: {entries:?}"
        );

        stranger.close().await;
    })
    .await
}

/// An offer has to name the node that is dialling, so that admitting a join cannot add a
/// node that never asked to be added.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_offer_naming_another_node_is_refused() {
    bounded(async {
        let node = TestNode::spawn().await;
        let dialler = Peer::bind().await;
        let named = Peer::bind().await;
        let invite = issue(&node).await;

        // A real code, presented by a node that is not the one it claims joined.
        let answer = offer(&dialler, &node, *invite.secret(), named.addr()).await;

        let JoinWire::Rejected { reason } = answer else {
            panic!("an offer naming someone else was accepted: {answer:?}");
        };
        assert_eq!(reason, "the offer does not name the node that is dialling");

        // The refusal happened before the code was touched, so the node it was meant for can
        // still be joined with it.
        assert!(
            node.node.holds_invite(invite.secret()),
            "a mismatched offer spent the code"
        );

        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node reports its network");
        assert_eq!(network.network, None, "and it added no member: {network:?}");

        let answer = offer(&named, &node, *invite.secret(), named.addr()).await;
        assert!(
            matches!(answer, JoinWire::Accepted { .. }),
            "the code the mismatched offer tried to use still works: {answer:?}"
        );

        dialler.close().await;
        named.close().await;
    })
    .await
}

/// A join is an offer or nothing: a node does not wait forever for one, and does not
/// answer a connection that never makes one.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_connection_that_offers_nothing_is_closed() {
    bounded(async {
        let node = TestNode::spawn().await;
        let stranger = Peer::bind().await;

        let connection = stranger
            .dial(node.addr(), JOIN_ALPN)
            .await
            .expect("a node offers the join protocol to anyone who asks");
        let (mut send, _recv) = connection
            .open_bi()
            .await
            .expect("open a stream to say nothing on");
        // Finished rather than dropped: the node sees a stream that ended with nothing on it,
        // which is what "no offer" means, rather than a stream it has to keep waiting for.
        send.finish().expect("finish the stream");

        let reason = refusal(&connection).await;
        assert!(
            reason.contains("offer"),
            "the node said {reason:?}, which does not say what it expected"
        );

        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node reports its network");
        assert_eq!(network.network, None, "{network:?}");

        stranger.close().await;
    })
    .await
}

/// A member may ask a node whether it is there, and the answer carries the nonce the
/// question was asked with.
///
/// The nonce is what makes a pong an answer to *this* ping rather than an answer to some
/// earlier question, so echoing it is the whole contract of a pong. And a ping is a
/// question rather than a claim, so answering one changes nobody's network.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_is_answered_a_pong_for_the_nonce_it_sent() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network_id, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;

        let connection = member_dial(&member, &node, network_id).await;
        let (mut send, mut recv) = connection
            .open_bi()
            .await
            .expect("a member may open a stream");

        let nonce = [0x11u8; NONCE_LEN];
        write_frame(&mut send, &MemberWire::Ping { nonce })
            .await
            .expect("send a ping");
        send.finish().expect("finish the stream");

        let answer = read_frame(&mut recv).await;
        let MemberWire::Pong { nonce: echoed } = answer else {
            panic!("a ping was answered with {answer:?}, not a pong");
        };
        assert_eq!(echoed, nonce, "a pong answers the ping it was sent for");

        // Nothing was stored, because nothing was claimed.
        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node reports its network");
        assert_eq!(
            network.members.iter().map(|m| m.node).collect::<Vec<_>>(),
            vec![member.id()],
            "a ping added no member: {network:?}",
        );

        member.close().await;
    })
    .await
}

/// A pong for a ping nobody sent is not an answer: a node believes only what carries the
/// nonce it asked with.
///
/// Without that, the first stray `Pong` on a connection would stand in for a live link, and
/// what `noos net` reports about a member would be a guess dressed up as an observation.
#[tokio::test(flavor = "multi_thread")]
async fn a_pong_for_another_ping_is_not_taken_as_an_answer() {
    bounded(async {
        let member = Peer::bind_member(WrongNonceMember).await;
        let (mut config, _network_id, dir) = seeded_config(&[member.addr()]);
        config.ping_limit = PING_LIMIT;
        let node = TestNode::spawn_in(config, dir).await;

        let mut client = node.client().await;
        // The node dials this member as it starts and holds that connection once its hello is
        // answered. Pinging first would race that dial: the ping's own connection is dropped when
        // its answer is refused, and a start-up connection held a moment later would be a link to
        // report. Waiting for it makes the ping reuse it, so the refusal is what drops it.
        until_held(&mut client, member.id()).await;

        let err = client
            .ping(member.id())
            .await
            .expect_err("the only answer on offer is for a ping nobody sent");

        // Not an unreachable node: something answered that dial, and what it said did not
        // match the question.
        match err {
            Error::Io(err) => assert!(
                err.to_string().contains("pong"),
                "the node said {err}, which does not name the answer it refused to believe",
            ),
            other => panic!("expected a refusal to believe a mismatched pong, got {other:?}"),
        }

        // So there is no link to report either.
        let network = client
            .network()
            .await
            .expect("the node reports its network");
        let listed = network
            .member(member.id())
            .expect("a member is still a member");
        assert_eq!(listed.connection, None, "{listed:?}");

        member.close().await;
    })
    .await
}

/// A member that finishes one stream and opens another on the same connection gets an answer
/// on the second, because a node keeps reading a member connection for as long as it holds it.
///
/// This is what makes holding a connection worth anything: the member on the other end has to be
/// able to use it again, rather than finding it open and unread.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_may_ping_again_on_the_connection_it_already_has() {
    bounded(async {
        let member = Peer::bind().await;
        let (mut config, network_id, dir) = seeded_config(&[member.addr()]);
        config.idle_limit = IDLE;
        let node = TestNode::spawn_in(config, dir).await;

        let connection = member_dial(&member, &node, network_id).await;

        for round in 0..2 {
            let (mut send, mut recv) = connection
                .open_bi()
                .await
                .expect("a member may open another stream on the connection it has");

            let nonce = [0x20u8 + round; NONCE_LEN];
            write_frame(&mut send, &MemberWire::Ping { nonce })
                .await
                .expect("send a ping");
            send.finish().expect("finish the stream");

            let answer = read_frame(&mut recv).await;
            let MemberWire::Pong { nonce: echoed } = answer else {
                panic!("the second ping was answered with {answer:?}, not a pong");
            };
            assert_eq!(
                echoed, nonce,
                "the pong answers the ping it was sent for: {round}"
            );
        }

        member.close().await;
    })
    .await
}

/// A node that already holds a connection to a member uses it, rather than dialling a new one
/// for every ping.
///
/// S counts the connections it was dialled on, which is the only way to see the difference from
/// outside: three pings and three connections look identical to the node sending them.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_ping_reuses_the_connection_this_node_already_holds() {
    bounded(async {
        let member = CountingMember::default();
        let s = Peer::bind_member(member.clone()).await;

        let (config, _network_id, dir) = seeded_config(&[s.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        // The node dials S as it starts; a ping sent before that dial is held would dial
        // again, which is a race, not reuse.
        let mut client = node.client().await;
        until_held(&mut client, s.id()).await;

        for round in 0..3 {
            client
                .ping(s.id())
                .await
                .expect("A pings S, reusing what it dialled the first time");
            let _ = round;
        }

        assert_eq!(
            member.count(),
            1,
            "three pings, one connection between them"
        );
        assert_eq!(
            member.hellos(),
            1,
            "and one sync: a connection that is already held is not synced again",
        );

        s.close().await;
    })
    .await
}

/// A peer that dials the join protocol and then does nothing at all is dropped within the
/// node's own join limit, rather than holding a handler open until the transport gives up on
/// the connection.
///
/// The existing "offers nothing" test is a peer that hangs up, which the node can see. This
/// is the other one: a connection that stays open and never even opens a stream, which only
/// a limit of the node's own ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_that_never_offers_anything_is_dropped_within_the_limit() {
    bounded(async {
        let node = spawn_changing_config(|config| config.join_limit = JOIN_LIMIT).await;
        let stranger = Peer::bind().await;

        let connection = stranger
            .dial(node.addr(), JOIN_ALPN)
            .await
            .expect("a node offers the join protocol to anyone who asks");
        // And then nothing: no stream, no offer, no hang-up. The connection just sits
        // there, which is the shape of this test.

        let started = Instant::now();
        let reason = refusal(&connection).await;
        let took = started.elapsed();

        assert!(
            reason.contains("offer"),
            "the node said {reason:?}, which does not say what it expected",
        );
        assert!(
            took < Duration::from_secs(2),
            "the node dropped the connection after {took:?}, which is not its join limit of \
             {JOIN_LIMIT:?} but the transport running out on an idle connection",
        );

        stranger.close().await;
    })
    .await
}

/// The two ALPNs are the whole door: a node does not answer a protocol it did not
/// register, so the membership check is not the only thing keeping it private.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_does_not_answer_a_protocol_it_did_not_register() {
    bounded(async {
        let node = TestNode::spawn().await;
        let stranger = Peer::bind().await;

        let err = stranger
            .dial(node.addr(), UNKNOWN_ALPN)
            .await
            .expect_err("no node speaks noos/nope/1");
        assert!(
            err.to_string().contains("protocol"),
            "the dial fails because nothing served that ALPN, not for a reason of its own: {err}",
        );

        stranger.close().await;
    })
    .await
}

/// A member that answers the dial and then says nothing costs a join its announcement
/// limit, and no more than that.
///
/// This is the case a dial failure cannot stand in for: the connection opens, so nothing is
/// refused, and only the announcement's own limit ends the wait. S joins for real, so that
/// A holds it as a member, and its handler then takes the member protocol and keeps quiet.
///
/// The members that do answer are still told: one member that will not acknowledge is not
/// allowed to stop the rest of the network from learning about a join.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_never_answers_costs_only_the_announcement_limit() {
    bounded(async {
        let a = spawn_changing_config(|config| config.announce_timeout = ANNOUNCE_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite_b = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite_b).await.expect("B joins A");

        // S is a member A can reach and cannot get an answer out of.
        let silent = Peer::bind_member(SilentMemberHandler).await;
        let invite_s = issue(&a).await;
        let joined = offer(&silent, &a, *invite_s.secret(), silent.addr()).await;
        assert!(
            matches!(joined, JoinWire::Accepted { .. }),
            "S joined A's network: {joined:?}",
        );

        // A holds a connection to B before C joins, so it tells B of C with one message on it.
        // Reached after S's join, whose announcement to B may have run out on a busy machine.
        reach(&a, b.id()).await;

        let c = TestNode::spawn().await;
        let invite_c = issue(&a).await;
        let mut client_c = c.client().await;

        let started = Instant::now();
        client_c.join(&invite_c).await.expect("C joins");
        let took = started.elapsed();

        assert!(
            took < Duration::from_secs(2),
            "A waited {took:?} to answer a join, with one member that never acknowledged and \
             an announcement limit of {ANNOUNCE_LIMIT:?}",
        );

        let network_b = client_b
            .network()
            .await
            .expect("B still answers its own commands");
        assert!(
            network_b.is_member(c.id()),
            "the member that did answer was told: {network_b:?}"
        );

        let mut client_a = a.client().await;
        let network_a = client_a.network().await.expect("network on A");
        assert!(network_a.is_member(c.id()), "A lists C: {network_a:?}");
        assert!(
            network_a.is_member(silent.id()),
            "and the member that never answered: {network_a:?}"
        );

        silent.close().await;
    })
    .await
}

/// A node that [reached](reach) a member holds a connection to it, so what it tells that member
/// next goes over that connection, with no dial first.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_holds_a_connection_to_a_member_it_reached() {
    bounded(async {
        let a = spawn_changing_config(|config| config.announce_timeout = ANNOUNCE_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite_b = issue(&a).await;
        b.client().await.join(&invite_b).await.expect("B joins A");
        reach(&a, b.id()).await;

        let network_a = a.client().await.network().await.expect("network on A");
        assert_eq!(
            network_a
                .member(b.id())
                .and_then(|member| member.connection),
            Some(Route::Direct),
            "A holds a connection to B: {network_a:?}",
        );
    })
    .await
}

// Helpers.

/// `node` pings `member`, so that it holds a connection to it from then on.
///
/// Within [`ANNOUNCE_LIMIT`], a member that has to be dialled first has to finish a handshake, a
/// hello and a sync, with a record write on each side, before it hears an announcement, which a
/// busy machine doesn't always do in 200 ms. On a held connection, the announcement and its
/// answer are all there is to wait for. The ping is bounded by the node's ping limit instead.
async fn reach(node: &TestNode, member: NodeId) {
    node.client()
        .await
        .ping(member)
        .await
        .expect("the node reaches its member");
}

/// A bare iroh endpoint: no data directory, no network record, no local socket. This is
/// who a node has to decide about: someone with nothing but an identity.
#[derive(Debug)]
pub struct Peer {
    endpoint: Endpoint,
    /// A peer that speaks a protocol has one, and stopping it is what lets the peer stop.
    router: Option<Router>,
}

impl Peer {
    /// Bind one on a free local port, with no relays and no address lookup, as a node in
    /// [`noos_node::NetworkMode::LocalOnly`](noos_node::NetworkMode::LocalOnly) has.
    pub async fn bind() -> Peer {
        let endpoint = Endpoint::builder(presets::Minimal)
            .portmapper_config(PortmapperConfig::Disabled)
            .bind()
            .await
            .expect("bind a test peer");
        Peer {
            endpoint,
            router: None,
        }
    }

    /// Bind one that answers `noos/member/2` with `handler`, and nothing else.
    ///
    /// This is a member as a node sees it: reachable, holding its own protocol, and free to
    /// answer badly or not at all. It is how a test sees what a node does when a member it
    /// dialled does not answer, refuses, or answers something it was not asked.
    pub async fn bind_member(handler: impl ProtocolHandler) -> Peer {
        let endpoint = Endpoint::builder(presets::Minimal)
            .portmapper_config(PortmapperConfig::Disabled)
            .bind()
            .await
            .expect("bind a test peer");

        let router = Router::builder(endpoint.clone())
            .accept(MEMBER_ALPN, handler)
            .spawn();

        Peer {
            endpoint,
            router: Some(router),
        }
    }

    /// Bind one that answers `alpn` with `handler`, and nothing else.
    pub async fn bind_with(alpn: &[u8], handler: impl ProtocolHandler) -> Peer {
        let endpoint = Endpoint::builder(presets::Minimal)
            .portmapper_config(PortmapperConfig::Disabled)
            .bind()
            .await
            .expect("bind a test peer");

        let router = Router::builder(endpoint.clone())
            .accept(alpn, handler)
            .spawn();

        Peer {
            endpoint,
            router: Some(router),
        }
    }

    /// This peer's node ID, which is what a node matches against its member list.
    pub fn id(&self) -> NodeId {
        self.endpoint.id().into()
    }

    /// Where to dial it.
    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// Dial `node` offering `alpn`. Failing here is a real answer: no node served that
    /// protocol.
    pub async fn dial(&self, node: EndpointAddr, alpn: &[u8]) -> Result<Connection, ConnectError> {
        self.endpoint.connect(node, alpn).await
    }

    /// Hang up one connection, leaving this peer running.
    pub async fn close_connection(&self, connection: &Connection) {
        connection.close(0u32.into(), b"done");
    }

    /// Stop it. A peer that is not closed keeps its port for the rest of the test run.
    pub async fn close(self) {
        if let Some(router) = self.router {
            let _ = router.shutdown().await;
        }
        self.endpoint.close().await;
    }
}

/// A member protocol handler that accepts and never answers.
///
/// The dial to it succeeds, so nothing is refused, and the only thing that ends the wait is
/// whatever limit the dialling side has.
#[derive(Debug, Clone)]
pub(crate) struct SilentMemberHandler;

impl ProtocolHandler for SilentMemberHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // Take the stream, say nothing, and hold the connection open until the other side
        // gives up: which is the point, because "not yet" has to look different from
        // "refused" for the limit to be what decides it.
        let _streams = connection.accept_bi().await?;
        let _ = connection.closed().await;
        Ok(())
    }
}

/// A member protocol handler that answers a ping with a pong for a different nonce.
///
/// It answers the dial, and it answers it promptly, so nothing about it looks like a member
/// that is not there. What it is not is an answer to the question that was asked.
#[derive(Debug, Clone)]
pub(crate) struct WrongNonceMember;

impl ProtocolHandler for WrongNonceMember {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        answer_hello(&connection, &[]).await?;

        // Every stream it took, kept open until the dialler hangs up, as a node does with its
        // own: closing while an answer is still buffered is how an answer that was sent turns
        // into one that never arrived, and a stream it dropped unanswered would be an answer of
        // its own. The dialler hanging up is what ends the loop.
        let mut streams = Vec::new();
        while let Ok((mut send, mut recv)) = connection.accept_bi().await {
            let message: MemberWire = read_frame(&mut recv).await;
            // Asked something other than whether it is there, such as the sync a node starts
            // with: it has no answer for that.
            if let MemberWire::Ping { .. } = message {
                write_frame(
                    &mut send,
                    &MemberWire::Pong {
                        nonce: [0u8; NONCE_LEN],
                    },
                )
                .await
                .map_err(AcceptError::from_err)?;
                send.finish().map_err(AcceptError::from_err)?;
            }

            streams.push((send, recv));
        }

        Ok(())
    }
}

/// A member protocol handler that answers every ping on a connection, and counts the
/// connections it was dialled on.
///
/// The count is the seam a test needs to see connection reuse from outside: a node that dialled
/// three times and a node that dialled once both answer three pings.
#[derive(Debug, Clone, Default)]
pub(crate) struct CountingMember {
    connections: Arc<AtomicUsize>,
    hellos: Arc<AtomicUsize>,
}

impl CountingMember {
    /// How many connections this member has been dialled on.
    pub(crate) fn count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// How many hellos, and so syncs, it has answered.
    pub(crate) fn hellos(&self) -> usize {
        self.hellos.load(Ordering::SeqCst)
    }
}

impl ProtocolHandler for CountingMember {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        self.connections.fetch_add(1, Ordering::SeqCst);

        answer_hello(&connection, &[]).await?;
        self.hellos.fetch_add(1, Ordering::SeqCst);

        // Keep answering on whatever streams this connection carries, as a node does with a
        // member it holds a connection to.
        loop {
            let Ok((mut send, mut recv)) = connection.accept_bi().await else {
                break;
            };

            let MemberWire::Ping { nonce } = read_frame(&mut recv).await else {
                return Ok(());
            };

            write_frame(&mut send, &MemberWire::Pong { nonce })
                .await
                .map_err(AcceptError::from_err)?;
            send.finish().map_err(AcceptError::from_err)?;
        }

        Ok(())
    }
}

/// A member protocol handler that answers a hello for whatever network it is asked about
/// with a *different* network, and then a sync naming `entries`.
///
/// No real node does this: one not in the dialler's network says so. It is here to see that
/// a node does not merge a list for a network other than its own, whatever it is told.
#[derive(Debug, Clone)]
pub(crate) struct OtherNetworkMember {
    entries: Vec<EntryWire>,
}

impl ProtocolHandler for OtherNetworkMember {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let (mut send, mut recv) = connection.accept_bi().await?;

        let MemberWire::Hello { .. } = read_frame(&mut recv).await else {
            return Ok(());
        };
        let welcome = MemberWire::Welcome {
            network: *NetworkId::generate().as_bytes(),
            counter: 0,
        };
        let sync = MemberWire::Sync {
            counter: 0,
            entries: self.entries.clone(),
            addr: nobody(),
        };
        // Both at once: a node that sent its own sync after the welcome gets this one back,
        // and a node that stopped at the welcome never reads it.
        write_frame(&mut send, &welcome)
            .await
            .map_err(AcceptError::from_err)?;
        write_frame(&mut send, &sync)
            .await
            .map_err(AcceptError::from_err)?;
        let _ = send.finish();

        let _ = connection.closed().await;
        Ok(())
    }
}

/// A join protocol handler that takes an offer, says so, and holds its answer until told:
/// a join that is part-way through for as long as a test needs it to be.
#[derive(Debug, Clone)]
pub(crate) struct HeldInviter {
    /// Notified once the offer has arrived.
    offered: Arc<tokio::sync::Notify>,
    /// Waited on before the join is refused.
    answer: Arc<tokio::sync::Notify>,
}

impl ProtocolHandler for HeldInviter {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let (mut send, mut recv) = connection.accept_bi().await?;
        let JoinWire::Offer { .. } = read_frame(&mut recv).await else {
            return Ok(());
        };
        self.offered.notify_one();

        self.answer.notified().await;
        write_frame(
            &mut send,
            &JoinWire::Rejected {
                reason: "held, then refused".to_string(),
            },
        )
        .await
        .map_err(AcceptError::from_err)?;
        send.finish().map_err(AcceptError::from_err)?;

        let _ = connection.closed().await;
        Ok(())
    }
}

/// Answer the hello a node opens a connection with, as a member of whatever network it
/// claims: a welcome for that network, then a sync carrying `entries` for the node's own.
async fn answer_hello(connection: &Connection, entries: &[EntryWire]) -> Result<(), AcceptError> {
    let (mut send, mut recv) = connection.accept_bi().await?;

    let MemberWire::Hello { network, .. } = read_frame(&mut recv).await else {
        panic!("a node opens a member connection with something other than a hello");
    };
    write_frame(
        &mut send,
        &MemberWire::Welcome {
            network,
            counter: 0,
        },
    )
    .await
    .map_err(AcceptError::from_err)?;

    let MemberWire::Sync { .. } = read_frame(&mut recv).await else {
        panic!("a node answers a welcome with something other than its sync");
    };
    write_frame(
        &mut send,
        &MemberWire::Sync {
            counter: 0,
            entries: entries.to_vec(),
            addr: nobody(),
        },
    )
    .await
    .map_err(AcceptError::from_err)?;
    send.finish().map_err(AcceptError::from_err)?;

    Ok(())
}

/// Open a member connection's first stream and send a hello claiming `network` with
/// `counter`, returning the stream for whatever comes next.
async fn hello(
    connection: &Connection,
    network: NetworkId,
    counter: u64,
) -> (iroh::endpoint::SendStream, iroh::endpoint::RecvStream) {
    let (mut send, recv) = connection.open_bi().await.expect("open the first stream");
    write_frame(
        &mut send,
        &MemberWire::Hello {
            network: *network.as_bytes(),
            counter,
        },
    )
    .await
    .expect("send a hello");

    (send, recv)
}

/// An address for a node nobody runs, which a node ignores in a sync: it is not the
/// sender's. What a mock member sends where a real one would send its own address.
fn nobody() -> EndpointAddr {
    EndpointAddr::new(SecretKey::generate().public())
}

/// Greet a node as a member of `network`: the hello, then a sync of `entries`, returning
/// the node's sync. The sync carries no address of the sender's: see [`greet_with`].
async fn greet(connection: &Connection, network: NetworkId, entries: Vec<EntryWire>) -> MemberWire {
    greet_with(connection, network, 0, entries, nobody()).await
}

/// [`greet`], with the sync carrying `counter` and `addr` as the sender's own address.
async fn greet_with(
    connection: &Connection,
    network: NetworkId,
    counter: u64,
    entries: Vec<EntryWire>,
    addr: EndpointAddr,
) -> MemberWire {
    let (mut send, mut recv) = hello(connection, network, counter).await;

    let welcome = read_frame(&mut recv).await;
    let MemberWire::Welcome {
        network: theirs, ..
    } = welcome
    else {
        panic!("a member's hello was answered with {welcome:?}, not a welcome");
    };
    assert_eq!(
        theirs,
        *network.as_bytes(),
        "the welcome claims the same network"
    );

    write_frame(
        &mut send,
        &MemberWire::Sync {
            counter,
            entries,
            addr,
        },
    )
    .await
    .expect("send a sync");
    send.finish().expect("finish the first stream");

    read_frame(&mut recv).await
}

/// Dial `node` as `member` of `network`, and do the hello and sync every new member
/// connection starts with, so the connection is ready for anything else.
async fn member_dial(member: &Peer, node: &TestNode, network: NetworkId) -> Connection {
    let connection = member
        .dial(node.addr(), MEMBER_ALPN)
        .await
        .expect("a member of this node's network is let in");
    let answer = greet(&connection, network, Vec::new()).await;
    assert!(
        matches!(answer, MemberWire::Sync { .. }),
        "the node answered a sync with {answer:?}"
    );

    connection
}

/// Why a node closed a connection it refused, as the dialler is told it.
pub(crate) async fn refusal(connection: &Connection) -> String {
    match connection.closed().await {
        ConnectionError::ApplicationClosed(close) => {
            String::from_utf8_lossy(close.reason.as_ref()).into_owned()
        }
        other => panic!("closed with {other:?}, not an application close"),
    }
}

/// Offer `secret` on the join protocol, naming `joiner` as the node joining, and read
/// the answer. A node answers only after it has saved what the join changed, so the
/// answer alone is enough to know what the node did.
async fn offer(
    dialler: &Peer,
    node: &TestNode,
    secret: [u8; 32],
    joiner: EndpointAddr,
) -> JoinWire {
    let connection = dialler
        .dial(node.addr(), JOIN_ALPN)
        .await
        .expect("a node offers the join protocol to anyone who asks");

    let (mut send, mut recv) = connection.open_bi().await.expect("open a join stream");

    // A dialler that has never stamped anything: its counter is 0.
    write_frame(
        &mut send,
        &JoinWire::Offer {
            secret,
            joiner,
            counter: 0,
        },
    )
    .await
    .expect("send an offer");
    send.finish().expect("finish the stream");

    let answer = read_frame(&mut recv).await;
    // Reading the answer first, then closing: a node keeps the connection open until the
    // dialler hangs up, because its own answer may still be on its way out.
    dialler.close_connection(&connection).await;

    answer
}

/// Announce `entry` on an open member connection and wait for the answer, which is what
/// makes these tests deterministic: a node answers only after it has stored the
/// announcement.
async fn announce(connection: &Connection, entry: EntryWire) {
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .expect("a member may open a stream");

    write_frame(&mut send, &MemberWire::Announce { entry })
        .await
        .expect("send an announcement");
    send.finish().expect("finish the stream");

    let reply = read_frame(&mut recv).await;
    assert!(
        matches!(reply, MemberWire::Ack),
        "the node answered {reply:?}, not an acknowledgement"
    );
}

/// A node's record with its nodes in ID order, so two reads compare by content: a seeded
/// record lists them in the order the test wrote them, and the node writes them sorted.
fn sorted_record(config: &noos_node::Config) -> serde_json::Value {
    let mut record = read_record(config);
    if let Some(nodes) = record["nodes"].as_array_mut() {
        nodes.sort_by_key(|node| node["id"].as_str().map(str::to_owned));
    }
    record
}

/// Send a `Leaving` on its own stream, and read the answer: `None` when the node finished
/// the stream without one.
async fn leaving(
    connection: &Connection,
    stamp: u64,
    by: NodeId,
    status: StatusWire,
) -> Option<MemberWire> {
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .expect("a member may open a stream");

    let change = ChangeWire {
        stamp,
        by: by.into(),
        status,
    };
    write_frame(&mut send, &MemberWire::Leaving { change })
        .await
        .expect("send a leaving");
    send.finish().expect("finish the stream");

    let rest = recv.read_to_end(1 << 16).await.expect("read the answer");
    if rest.is_empty() {
        return None;
    }
    Some(postcard::from_bytes(&rest[4..]).expect("decode the answer"))
}

/// Send one frame: the 4-byte big-endian length, then that many bytes of postcard.
pub(crate) async fn write_frame<W, M>(writer: &mut W, message: &M) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
    M: Serialize,
{
    let body = postcard::to_allocvec(message).expect("encode a message");
    let len = u32::try_from(body.len()).expect("a message fits a frame");

    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&body).await?;
    writer.flush().await
}

/// Read one frame, panicking on a frame that is not there or not the message expected.
pub(crate) async fn read_frame<R, M>(reader: &mut R) -> M
where
    R: AsyncRead + Unpin,
    M: DeserializeOwned,
{
    let mut len = [0u8; 4];
    reader
        .read_exact(&mut len)
        .await
        .expect("read a frame length");

    let len = u32::from_be_bytes(len) as usize;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await.expect("read a frame");

    postcard::from_bytes(&body).expect("decode a message")
}

/// The ALPN a member forwards an exposed socket on, spelled out for the same reason as the
/// others.
#[cfg(unix)]
const FORWARD_ALPN: &[u8] = b"noos/forward/1";

/// The messages on the forward protocol: what the dialler opens with, and the three answers.
/// After `Connected`, the stream carries the socket's bytes and nothing else.
#[cfg(unix)]
#[derive(Debug, Serialize, Deserialize)]
enum ForwardWire {
    /// "Join this stream to the socket you expose as `name`": the network the dialler claims,
    /// and the name.
    Open { network: [u8; 16], name: String },
    /// "Joined": from here on, the stream is the socket's.
    Connected,
    /// "I don't expose that name."
    NotExposed,
    /// "I expose it, and couldn't connect to it."
    CouldNotConnect,
}

/// A node with `member` in its network that exposes a socket of the test's own as `web`, and
/// that socket's listener.
#[cfg(unix)]
async fn exposing_node(member: &Peer) -> (TestNode, NetworkId, tokio::net::UnixListener) {
    let (config, network, dir) = seeded_config(&[member.addr()]);
    let path = dir.path().join("web.sock");
    let listener = tokio::net::UnixListener::bind(&path).expect("bind the exposed socket");
    let node = TestNode::spawn_in(config, dir).await;
    node.client()
        .await
        .expose(&"web".parse().expect("a name"), &path)
        .await
        .expect("expose the socket");

    (node, network, listener)
}

/// Open a forward on `connection` for `name`, claiming `network`, and read the answer.
#[cfg(unix)]
async fn open_forward(
    connection: &Connection,
    network: NetworkId,
    name: &str,
) -> (
    iroh::endpoint::SendStream,
    iroh::endpoint::RecvStream,
    ForwardWire,
) {
    let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
    write_frame(
        &mut send,
        &ForwardWire::Open {
            network: *network.as_bytes(),
            name: name.to_owned(),
        },
    )
    .await
    .expect("ask for a name");
    let answer = read_frame(&mut recv).await;

    (send, recv, answer)
}

/// A stranger that asks a node for a name it exposes is closed on as not a member, and the socket
/// is never connected to.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_cannot_reach_an_exposed_socket() {
    bounded(async {
        let member = Peer::bind().await;
        let (node, network, listener) = exposing_node(&member).await;
        let stranger = Peer::bind().await;

        let connection = stranger
            .dial(node.addr(), FORWARD_ALPN)
            .await
            .expect("a node offers the forward protocol to anyone who asks");
        let (mut send, _recv) = connection.open_bi().await.expect("open a stream");
        let open = ForwardWire::Open {
            network: *network.as_bytes(),
            name: "web".to_owned(),
        };
        write_frame(&mut send, &open).await.ok();

        let reason = refusal(&connection).await;
        assert!(reason.contains("not a member"), "{reason:?}");
        assert!(
            tokio::time::timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_err(),
            "the exposed socket was never connected to"
        );

        stranger.close().await;
        member.close().await;
    })
    .await
}

/// A member that claims another network is refused the same way.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_member_claiming_another_network_cannot_reach_an_exposed_socket() {
    bounded(async {
        let member = Peer::bind().await;
        let (node, _network, listener) = exposing_node(&member).await;

        let connection = member
            .dial(node.addr(), FORWARD_ALPN)
            .await
            .expect("a node offers the forward protocol");
        let (mut send, _recv) = connection.open_bi().await.expect("open a stream");
        let open = ForwardWire::Open {
            network: *NetworkId::generate().as_bytes(),
            name: "web".to_owned(),
        };
        write_frame(&mut send, &open).await.ok();

        let reason = refusal(&connection).await;
        assert!(reason.contains("not a member"), "{reason:?}");
        assert!(
            tokio::time::timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_err(),
            "the exposed socket was never connected to"
        );

        member.close().await;
    })
    .await
}

/// A member is told a name the node doesn't expose is not exposed, and is joined to the socket of
/// one it does: what it writes arrives there, and what the socket writes comes back.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_member_reaches_only_the_names_a_node_exposes() {
    bounded(async {
        let member = Peer::bind().await;
        let (node, network, listener) = exposing_node(&member).await;

        let connection = member
            .dial(node.addr(), FORWARD_ALPN)
            .await
            .expect("a node offers the forward protocol");
        let (_send, _recv, answer) = open_forward(&connection, network, "db").await;
        assert!(matches!(answer, ForwardWire::NotExposed), "{answer:?}");
        member.close_connection(&connection).await;

        let connection = member
            .dial(node.addr(), FORWARD_ALPN)
            .await
            .expect("a node offers the forward protocol");
        let (mut send, mut recv, answer) = open_forward(&connection, network, "web").await;
        assert!(matches!(answer, ForwardWire::Connected), "{answer:?}");

        let (mut socket, _) = listener.accept().await.expect("the socket is connected to");
        send.write_all(b"ping").await.expect("write to the socket");
        let mut asked = [0; 4];
        socket.read_exact(&mut asked).await.expect("read the bytes");
        assert_eq!(&asked, b"ping");
        socket.write_all(b"pong").await.expect("answer");
        let mut answered = [0; 4];
        recv.read_exact(&mut answered)
            .await
            .expect("read the answer");
        assert_eq!(&answered, b"pong");

        member.close_connection(&connection).await;
        member.close().await;
    })
    .await
}

/// A member is told a node couldn't connect to a name whose socket has nothing accepting on it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_name_with_nothing_accepting_is_answered_could_not_connect() {
    bounded(async {
        let member = Peer::bind().await;
        let (node, network, listener) = exposing_node(&member).await;
        drop(listener);

        let connection = member
            .dial(node.addr(), FORWARD_ALPN)
            .await
            .expect("a node offers the forward protocol");
        let (_send, _recv, answer) = open_forward(&connection, network, "web").await;
        assert!(matches!(answer, ForwardWire::CouldNotConnect), "{answer:?}");

        member.close_connection(&connection).await;
        member.close().await;
    })
    .await
}

/// The ALPN a member runs a command on another node on, spelled out for the same reason as the
/// others.
const RUN_ALPN: &[u8] = b"noos/run/1";

/// The messages on the run protocol's first stream: what the dialler starts with, and the
/// answers. After `Started`, the dialler's half of that stream carries the command's stdin, and
/// the answerer's ends with `Ended`. The command's stdout and stderr each come on a stream the
/// answerer opens, starting with one byte: 1 for stdout, 2 for stderr.
#[derive(Debug, Serialize, Deserialize)]
enum RunWire {
    /// "Run this command": the network the dialler claims, and the program and its arguments.
    Start {
        network: [u8; 16],
        command: Vec<Vec<u8>>,
    },
    /// "It runs."
    Started,
    /// "You may not run commands on me."
    NotAllowed,
    /// "You may, and it didn't start."
    CouldNotStart,
    /// "It ended, with this exit code."
    Ended { code: i32 },
}

/// A command to run, which none of the refusals below should get as far as running.
fn some_command() -> Vec<Vec<u8>> {
    vec![b"noos-no-such-program".to_vec(), b"an argument".to_vec()]
}

/// The lines of the `runs.log` of the node in `config`, none when it isn't there.
fn runs_log(config: &noos_node::Config) -> Vec<String> {
    match std::fs::read_to_string(config.runs_log_path()) {
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(_) => Vec::new(),
    }
}

/// Send `Start` on a new stream of `connection`, claiming `network`.
async fn start_run(
    connection: &Connection,
    network: NetworkId,
    command: Vec<Vec<u8>>,
) -> (iroh::endpoint::SendStream, iroh::endpoint::RecvStream) {
    let (mut send, recv) = connection.open_bi().await.expect("open a stream");
    let start = RunWire::Start {
        network: *network.as_bytes(),
        command,
    };
    write_frame(&mut send, &start).await.ok();
    (send, recv)
}

/// A stranger that asks a node to run a command is closed on as not a member, and the node logs
/// nothing about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_cannot_run_a_command() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let stranger = Peer::bind().await;

        let connection = stranger
            .dial(node.addr(), RUN_ALPN)
            .await
            .expect("a node offers the run protocol to anyone who asks");
        // The node closes on a stranger before reading anything, so the stream may already be
        // refused by the time it is opened.
        if let Ok((mut send, _recv)) = connection.open_bi().await {
            let start = RunWire::Start {
                network: *network.as_bytes(),
                command: some_command(),
            };
            write_frame(&mut send, &start).await.ok();
        }

        let reason = refusal(&connection).await;
        assert!(reason.contains("not a member"), "{reason:?}");
        assert_eq!(runs_log(&node.config), Vec::<String>::new());

        stranger.close().await;
        member.close().await;
    })
    .await
}

/// A member that claims another network is refused the same way, even one this node lets run
/// commands.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_claiming_another_network_cannot_run_a_command() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, _network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        node.client()
            .await
            .accept_runs_add(member.id())
            .await
            .expect("let the member run commands");

        let connection = member
            .dial(node.addr(), RUN_ALPN)
            .await
            .expect("a node offers the run protocol");
        let _streams = start_run(&connection, NetworkId::generate(), some_command()).await;

        let reason = refusal(&connection).await;
        assert!(reason.contains("not a member"), "{reason:?}");
        assert_eq!(runs_log(&node.config), Vec::<String>::new());

        member.close().await;
    })
    .await
}

/// A member this node doesn't let run commands is answered `NotAllowed`, and the refusal is
/// logged with the command it asked for.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_not_allowed_is_refused_and_the_refusal_logged() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;

        let connection = member
            .dial(node.addr(), RUN_ALPN)
            .await
            .expect("a node offers the run protocol");
        let (_send, mut recv) = start_run(&connection, network, some_command()).await;
        let answer: RunWire = read_frame(&mut recv).await;

        assert!(matches!(answer, RunWire::NotAllowed), "{answer:?}");
        let lines = runs_log(&node.config);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].ends_with(&format!(
                " {} refused [\"noos-no-such-program\",\"an argument\"]",
                member.id()
            )),
            "{}",
            lines[0]
        );

        member.close_connection(&connection).await;
        member.close().await;
    })
    .await
}

/// An allowed member that asks for a program the node doesn't have is answered `CouldNotStart`.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_cannot_start_is_answered_could_not_start() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        node.client()
            .await
            .accept_runs_add(member.id())
            .await
            .expect("let the member run commands");

        let connection = member
            .dial(node.addr(), RUN_ALPN)
            .await
            .expect("a node offers the run protocol");
        let (_send, mut recv) = start_run(&connection, network, some_command()).await;
        let answer: RunWire = read_frame(&mut recv).await;

        assert!(matches!(answer, RunWire::CouldNotStart), "{answer:?}");

        member.close_connection(&connection).await;
        member.close().await;
    })
    .await
}

/// An allowed member's command runs: it is answered `Started`, its stdout comes on a stream of its
/// own, and `Ended` carries its exit code.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn an_allowed_member_runs_a_command() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        node.client()
            .await
            .accept_runs_add(member.id())
            .await
            .expect("let the member run commands");

        let connection = member
            .dial(node.addr(), RUN_ALPN)
            .await
            .expect("a node offers the run protocol");
        let command = vec![b"printf".to_vec(), b"%s".to_vec(), b"hi there".to_vec()];
        let (mut send, mut recv) = start_run(&connection, network, command).await;
        let answer: RunWire = read_frame(&mut recv).await;
        assert!(matches!(answer, RunWire::Started), "{answer:?}");
        send.finish().expect("end its stdin");

        let mut outputs = Vec::new();
        for _ in 0..2 {
            let mut stream = connection.accept_uni().await.expect("an output stream");
            let bytes = stream.read_to_end(1 << 16).await.expect("its bytes");
            outputs.push(bytes);
        }
        outputs.sort();
        assert_eq!(outputs, [b"\x01hi there".to_vec(), b"\x02".to_vec()]);

        let ended: RunWire = read_frame(&mut recv).await;
        assert!(matches!(ended, RunWire::Ended { code: 0 }), "{ended:?}");

        member.close_connection(&connection).await;
        member.close().await;
    })
    .await
}
