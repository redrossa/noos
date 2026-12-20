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

const JOIN_ALPN: &[u8] = b"noos/join/2";

const MEMBER_ALPN: &[u8] = b"noos/member/2";

const UNKNOWN_ALPN: &[u8] = b"noos/nope/1";

const ANNOUNCE_LIMIT: Duration = Duration::from_millis(200);

const JOIN_LIMIT: Duration = Duration::from_millis(200);

const NONCE_LEN: usize = 16;

const PING_LIMIT: Duration = Duration::from_millis(200);

const IDLE: Duration = Duration::from_millis(300);

#[derive(Debug, Serialize, Deserialize)]
enum MemberWire {
    Announce {
        entry: EntryWire,
    },
    Ack,
    Ping {
        nonce: [u8; NONCE_LEN],
    },
    Pong {
        nonce: [u8; NONCE_LEN],
    },
    Hello {
        network: [u8; 16],
        counter: u64,
    },
    Welcome {
        network: [u8; 16],
        counter: u64,
    },
    NotInNetwork {
        counter: u64,
    },
    Sync {
        counter: u64,
        entries: Vec<EntryWire>,
        addr: EndpointAddr,
    },
    Leaving {
        change: ChangeWire,
    },
}

#[derive(Debug, Serialize, Deserialize)]
enum JoinWire {
    Offer {
        secret: [u8; 32],
        joiner: EndpointAddr,
        counter: u64,
    },
    Accepted {
        network: [u8; 16],
        counter: u64,
        entries: Vec<EntryWire>,
    },
    Rejected {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EntryWire {
    addr: EndpointAddr,
    addr_stamp: u64,
    change: ChangeWire,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChangeWire {
    stamp: u64,
    by: EndpointId,
    status: StatusWire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum StatusWire {
    Joined,
    Left,
}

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

#[tokio::test(flavor = "multi_thread")]
async fn only_members_may_open_the_member_protocol() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let stranger = Peer::bind().await;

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
    .await;
}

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
    .await;
}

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

        let sync = MemberWire::Sync {
            counter: 0,
            entries: vec![joined(&pushed.addr(), 2, member.id())],
            addr: member.addr(),
        };
        write_frame(&mut send, &sync).await.ok();
        let _ = send.finish();
        close_connection(&connection);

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
    .await;
}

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
    .await;
}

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
    .await;
}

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
    .await;
}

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
    .await;
}

fn stale(node: NodeId) -> EndpointAddr {
    EndpointAddr::from_parts(
        EndpointId::from(node),
        [iroh::TransportAddr::Ip(std::net::SocketAddr::from((
            std::net::Ipv4Addr::LOCALHOST,
            9,
        )))],
    )
}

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
        let outcome = joining.await.expect("the join task");
        assert!(
            matches!(outcome, Err(Error::Rejected { .. })),
            "{outcome:?}"
        );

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
    .await;
}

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
    .await;
}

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
    .await;
}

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
    .await;
}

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
    .await;
}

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
    .await;
}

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
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leaving_that_is_not_the_senders_own_leave_changes_nothing() {
    bounded(async {
        let member = Peer::bind().await;
        let other = Peer::bind().await;
        let (config, network_id, dir) = seeded_config(&[member.addr(), other.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let connection = member_dial(&member, &node, network_id).await;
        let before = sorted_record(&node.config);

        let reply = leaving(&connection, 9, other.id(), StatusWire::Left).await;
        assert!(reply.is_none(), "not acknowledged: {reply:?}");
        let reply = leaving(&connection, 9, member.id(), StatusWire::Joined).await;
        assert!(reply.is_none(), "not acknowledged: {reply:?}");

        assert_eq!(sorted_record(&node.config), before, "nothing changed");

        member.close().await;
        other.close().await;
    })
    .await;
}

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
    .await;
}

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
    .await;
}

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
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_join_offer_naming_another_node_is_refused() {
    bounded(async {
        let node = TestNode::spawn().await;
        let dialler = Peer::bind().await;
        let named = Peer::bind().await;
        let invite = issue(&node).await;

        let answer = offer(&dialler, &node, *invite.secret(), named.addr()).await;

        let JoinWire::Rejected { reason } = answer else {
            panic!("an offer naming someone else was accepted: {answer:?}");
        };
        assert_eq!(reason, "the offer does not name the node that is dialling");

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
    .await;
}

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
    .await;
}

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
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pong_for_another_ping_is_not_taken_as_an_answer() {
    bounded(async {
        let member = Peer::bind_member(WrongNonceMember).await;
        let (mut config, _network_id, dir) = seeded_config(&[member.addr()]);
        config.ping_limit = PING_LIMIT;
        let node = TestNode::spawn_in(config, dir).await;

        let mut client = node.client().await;
        until_held(&mut client, member.id()).await;

        let err = client
            .ping(member.id())
            .await
            .expect_err("the only answer on offer is for a ping nobody sent");

        match err {
            Error::Io(err) => assert!(
                err.to_string().contains("pong"),
                "the node said {err}, which does not name the answer it refused to believe",
            ),
            other => panic!("expected a refusal to believe a mismatched pong, got {other:?}"),
        }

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
    .await;
}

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
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_ping_reuses_the_connection_this_node_already_holds() {
    bounded(async {
        let member = CountingMember::default();
        let s = Peer::bind_member(member.clone()).await;

        let (config, _network_id, dir) = seeded_config(&[s.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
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
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_join_that_never_offers_anything_is_dropped_within_the_limit() {
    bounded(async {
        let node = spawn_changing_config(|config| config.join_limit = JOIN_LIMIT).await;
        let stranger = Peer::bind().await;

        let connection = stranger
            .dial(node.addr(), JOIN_ALPN)
            .await
            .expect("a node offers the join protocol to anyone who asks");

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
    .await;
}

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
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_never_answers_costs_only_the_announcement_limit() {
    bounded(async {
        let a = spawn_changing_config(|config| config.announce_timeout = ANNOUNCE_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite_b = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite_b).await.expect("B joins A");

        let silent = Peer::bind_member(SilentMemberHandler).await;
        let invite_s = issue(&a).await;
        let joined = offer(&silent, &a, *invite_s.secret(), silent.addr()).await;
        assert!(
            matches!(joined, JoinWire::Accepted { .. }),
            "S joined A's network: {joined:?}",
        );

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
    .await;
}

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
    .await;
}

async fn reach(node: &TestNode, member: NodeId) {
    node.client()
        .await
        .ping(member)
        .await
        .expect("the node reaches its member");
}

#[derive(Debug)]
pub struct Peer {
    endpoint: Endpoint,
    router: Option<Router>,
}

impl Peer {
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

    pub fn id(&self) -> NodeId {
        self.endpoint.id().into()
    }

    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    pub async fn dial(&self, node: EndpointAddr, alpn: &[u8]) -> Result<Connection, ConnectError> {
        self.endpoint.connect(node, alpn).await
    }

    pub async fn close(self) {
        if let Some(router) = self.router {
            let _ = router.shutdown().await;
        }
        self.endpoint.close().await;
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SilentMemberHandler;

impl ProtocolHandler for SilentMemberHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let _streams = connection.accept_bi().await?;
        let _ = connection.closed().await;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct WrongNonceMember;

impl ProtocolHandler for WrongNonceMember {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        answer_hello(&connection, &[]).await?;

        let mut streams = Vec::new();
        while let Ok((mut send, mut recv)) = connection.accept_bi().await {
            let message: MemberWire = read_frame(&mut recv).await;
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

#[derive(Debug, Clone, Default)]
pub(crate) struct CountingMember {
    connections: Arc<AtomicUsize>,
    hellos: Arc<AtomicUsize>,
}

impl CountingMember {
    pub(crate) fn count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    pub(crate) fn hellos(&self) -> usize {
        self.hellos.load(Ordering::SeqCst)
    }
}

impl ProtocolHandler for CountingMember {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        self.connections.fetch_add(1, Ordering::SeqCst);

        answer_hello(&connection, &[]).await?;
        self.hellos.fetch_add(1, Ordering::SeqCst);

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

#[derive(Debug, Clone)]
pub(crate) struct HeldInviter {
    offered: Arc<tokio::sync::Notify>,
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

fn nobody() -> EndpointAddr {
    EndpointAddr::new(SecretKey::generate().public())
}

async fn greet(connection: &Connection, network: NetworkId, entries: Vec<EntryWire>) -> MemberWire {
    greet_with(connection, network, 0, entries, nobody()).await
}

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

pub(crate) async fn refusal(connection: &Connection) -> String {
    match connection.closed().await {
        ConnectionError::ApplicationClosed(close) => {
            String::from_utf8_lossy(close.reason.as_ref()).into_owned()
        }
        other => panic!("closed with {other:?}, not an application close"),
    }
}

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
    close_connection(&connection);

    answer
}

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

fn sorted_record(config: &noos_node::Config) -> serde_json::Value {
    let mut record = read_record(config);
    if let Some(nodes) = record["nodes"].as_array_mut() {
        nodes.sort_by_key(|node| node["id"].as_str().map(str::to_owned));
    }
    record
}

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

#[cfg(unix)]
const FORWARD_ALPN: &[u8] = b"noos/forward/1";

#[cfg(unix)]
#[derive(Debug, Serialize, Deserialize)]
enum ForwardWire {
    Open { network: [u8; 16], name: String },
    Connected,
    NotExposed,
    CouldNotConnect,
}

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
    .await;
}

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
    .await;
}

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
        close_connection(&connection);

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

        close_connection(&connection);
        member.close().await;
    })
    .await;
}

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

        close_connection(&connection);
        member.close().await;
    })
    .await;
}

const RUN_ALPN: &[u8] = b"noos/run/1";

#[derive(Debug, Serialize, Deserialize)]
enum RunWire {
    Start {
        network: [u8; 16],
        command: Vec<Vec<u8>>,
    },
    Started,
    NotAllowed,
    CouldNotStart,
    Ended {
        code: i32,
    },
}

fn some_command() -> Vec<Vec<u8>> {
    vec![b"noos-no-such-program".to_vec(), b"an argument".to_vec()]
}

fn runs_log(config: &noos_node::Config) -> Vec<String> {
    match std::fs::read_to_string(config.runs_log_path()) {
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(_) => Vec::new(),
    }
}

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
    .await;
}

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
    .await;
}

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

        close_connection(&connection);
        member.close().await;
    })
    .await;
}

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

        close_connection(&connection);
        member.close().await;
    })
    .await;
}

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

        close_connection(&connection);
        member.close().await;
    })
    .await;
}

fn close_connection(connection: &Connection) {
    connection.close(0u32.into(), b"done");
}
