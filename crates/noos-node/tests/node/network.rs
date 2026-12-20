use std::time::{Duration, Instant};

use iroh::{EndpointAddr, EndpointId, SecretKey, TransportAddr};
use noos_node::{DEFAULT_ANNOUNCE_TIMEOUT, Error, Member, Network, NetworkId, NodeId, Route};

use crate::common::{
    Status, TRIO_ANNOUNCE_LIMIT, TestNode, bounded, connected_trio, issue, joined_trio,
    keyed_config, read_record, record_entry, seeded_config, spawn_changing_config, stranger,
    until_network, write_record,
};
use crate::protocols::{CountingMember, Peer, SilentMemberHandler};

const STORED_NET_HEX: &str = "0f1e2d3c4b5a69780f1e2d3c4b5a6978";

const ANNOUNCE_LIMIT: Duration = Duration::from_millis(200);

const PING_LIMIT: Duration = Duration::from_millis(200);

#[tokio::test(flavor = "multi_thread")]
async fn a_node_in_no_network_reports_no_members() {
    bounded(async {
        let a = TestNode::spawn().await;
        let mut client_a = a.client().await;

        let network_a = client_a
            .network()
            .await
            .expect("a node answers a network request");

        assert_eq!(network_a, Network::default(), "{network_a:?}");
        assert_eq!(network_a.network, None, "A is in no network");
        assert!(
            network_a.members.is_empty(),
            "and has no members: {network_a:?}"
        );

        assert!(
            !a.config.network_path().exists(),
            "a node in no network must leave {} absent",
            a.config.network_path().display(),
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_on_disk_is_what_a_node_reports() {
    bounded(async {
        let known: NetworkId = STORED_NET_HEX.parse().expect("a network ID");
        let member = stranger();
        let left = NodeId::from(iroh::SecretKey::generate().public());

        let stopped = TestNode::spawn().await.stop().await;
        let record = stopped.config.network_path();
        let written = format!(
            r#"{{
  "version": 2,
  "counter": 4,
  "network": "{known}",
  "nodes": [
    {{
      "id": "{member}",
      "addr": {{ "stamp": 2, "addrs": [{{ "Ip": "127.0.0.1:44300" }}] }},
      "change": {{ "status": "joined", "stamp": 2, "by": "{member}" }}
    }},
    {{
      "id": "{left}",
      "addr": {{ "stamp": 1, "addrs": [{{ "Ip": "127.0.0.1:44301" }}] }},
      "change": {{ "status": "left", "stamp": 4, "by": "{left}" }}
    }}
  ]
}}"#,
        );
        std::fs::write(&record, &written).expect("write a record for the next node to read");

        let a = stopped.start().await;
        let mut client_a = a.client().await;

        let network_a = client_a
            .network()
            .await
            .expect("A reports the network its record holds");

        assert_eq!(network_a.network, Some(known), "the stored network ID");
        assert_eq!(
            network_a.members,
            [Member {
                node: member,
                connection: None,
            }],
            "and its member, with no link claimed: nothing has dialled it, and not the node \
             that left: {network_a:?}",
        );

        assert_eq!(
            std::fs::read_to_string(&record).expect("read the record"),
            written,
            "{} must be as it was left",
            record.display(),
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_refuses_to_start_over_a_record_it_cannot_read() {
    bounded(async {
        let stopped = TestNode::spawn().await.stop().await;
        std::fs::write(stopped.config.network_path(), r#"{"version":99}"#)
            .expect("write a record of an unknown shape");

        let err = noos_node::Node::spawn(stopped.config.clone())
            .await
            .expect_err("an unreadable record is not an empty network");

        assert!(matches!(err, Error::Io(_)), "{err:?}");
        assert!(
            format!("{err}").contains("version"),
            "and it says why: {err}",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn invite_and_join_makes_one_network_with_both_members() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;

        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A's network");

        let mut client_a = a.client().await;

        let network_a = client_a.network().await.expect("network on A");
        let network_b = client_b.network().await.expect("network on B");

        let network = network_a.network.expect("A's invite formed a network");
        assert_eq!(
            network_b.network,
            Some(network),
            "B joined that same network"
        );

        assert!(network_a.is_member(b.id()), "A should trust B");
        assert!(network_b.is_member(a.id()), "B should trust A");

        assert!(!network_a.is_member(a.id()), "A must not list itself");
        assert_eq!(network_a.members.len(), 1, "A lists only B: {network_a:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_member_lists_every_other_member() {
    bounded(async {
        let (_a, b, c, mut client_a, mut client_b, mut client_c) = joined_trio().await;

        let network_a = client_a.network().await.expect("network on A");
        let network_b = client_b.network().await.expect("network on B");
        let network_c = client_c.network().await.expect("network on C");

        let network = network_a.network.expect("A formed a network");
        assert_eq!(network_b.network, Some(network), "B: {network_b:?}");
        assert_eq!(network_c.network, Some(network), "C: {network_c:?}");

        assert!(
            network_b.is_member(c.id()),
            "B should list C, which A announced to it: {network_b:?}"
        );
        assert!(
            network_c.is_member(b.id()),
            "C should list B: {network_c:?}"
        );
        assert_eq!(network_a.members.len(), 2, "A: {network_a:?}");
        assert_eq!(network_b.members.len(), 2, "B: {network_b:?}");
        assert_eq!(network_c.members.len(), 2, "C: {network_c:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn any_member_can_invite() {
    bounded(async {
        let (a, b, _c, mut client_a, _client_b, _client_c) = joined_trio().await;

        let invite = issue(&b).await;
        let d = TestNode::spawn().await;
        let mut client_d = d.client().await;
        client_d.join(&invite).await.expect("D joins on B's invite");

        let network_a = client_a.network().await.expect("network on A");
        let network_d = client_d.network().await.expect("network on D");

        assert_eq!(network_d.network, network_a.network, "D joined B's network");

        assert!(
            network_a.is_member(d.id()),
            "A should list D: {network_a:?}"
        );
        assert_eq!(
            network_a.members.len(),
            3,
            "A lists B, C and D: {network_a:?}"
        );

        assert!(
            network_d.is_member(a.id()),
            "D should list A too: {network_d:?}"
        );
        assert_eq!(
            network_d.members.len(),
            3,
            "D lists A, B and C: {network_d:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_join_is_not_held_up_by_a_member_that_is_not_running() {
    const NOT_HELD_UP: Duration = DEFAULT_ANNOUNCE_TIMEOUT.checked_div(2).expect("2 is not 0");
    const POLL: Duration = Duration::from_millis(10);

    bounded(async {
        let a = spawn_changing_config(|config| config.announce_timeout = ANNOUNCE_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite_b = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite_b).await.expect("B joins A");
        let b_id = b.id();

        let _b_offline = b.stop().await;

        let c = TestNode::spawn().await;
        let c_id = c.id();
        let invite_c = issue(&a).await;
        let mut client_c = c.client().await;
        let mut watching_a = a.client().await;

        let mut not_yet_listed = Instant::now();
        let joining = tokio::spawn(async move {
            let joined = client_c.join(&invite_c).await;
            (Instant::now(), joined, client_c)
        });
        loop {
            let read_at = Instant::now();
            let network = watching_a.network().await.expect("network on A");
            if network.is_member(c_id) || joining.is_finished() {
                break;
            }
            not_yet_listed = read_at;
            tokio::time::sleep(POLL).await;
        }

        let (joined_at, joined, mut client_c) = joining.await.expect("C's join ran");
        joined.expect("C joins while the other member is offline");
        let took = joined_at.saturating_duration_since(not_yet_listed);

        assert!(
            took < NOT_HELD_UP,
            "one member that never answered cost {took:?}, and the announcement limit here \
             is {ANNOUNCE_LIMIT:?} — waiting for iroh to give up on it instead would cost far \
             more",
        );

        let mut client_a = a.client().await;
        let network_a = client_a.network().await.expect("network on A");
        assert!(
            network_a.is_member(c.id()),
            "A lists the node it admitted: {network_a:?}"
        );
        assert!(
            network_a.is_member(b_id),
            "and B, which it could not reach: {network_a:?}"
        );
        assert_eq!(network_a.members.len(), 2, "A lists B and C: {network_a:?}");

        let network_c = client_c.network().await.expect("network on C");
        assert!(network_c.is_member(a.id()), "C lists A: {network_c:?}");
        assert!(
            network_c.is_member(b_id),
            "and the member A could not tell: {network_c:?}"
        );
        assert_eq!(network_c.members.len(), 2, "C lists A and B: {network_c:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn join_while_in_a_network_is_refused_locally() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        let c = TestNode::spawn().await;

        let a_invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&a_invite).await.expect("B joins A");

        let network = client_b
            .network()
            .await
            .expect("network on B")
            .network
            .expect("B is in a network");

        let c_invite = issue(&c).await;
        let mut client_c = c.client().await;

        let err = client_b
            .join(&c_invite)
            .await
            .expect_err("a node is in at most one network");
        match err {
            Error::AlreadyInNetwork { network: got } => assert_eq!(got, network),
            other => panic!("expected AlreadyInNetwork, got {other:?}"),
        }

        let network_c = client_c.network().await.expect("network on C");
        assert_eq!(
            network_c.network, None,
            "C is still in no network: {network_c:?}"
        );
        assert!(
            network_c.members.is_empty(),
            "C has no members: {network_c:?}"
        );

        let network_b = client_b.network().await.expect("network on B");
        assert_eq!(network_b.network, Some(network));
        assert!(
            network_b.is_member(a.id()),
            "B still lists A: {network_b:?}"
        );
        assert_eq!(network_b.members.len(), 1, "B lists only A: {network_b:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn invite_is_single_use() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;

        let mut client_b = b.client().await;
        client_b
            .join(&invite)
            .await
            .expect("first join uses the invite");

        let c = TestNode::spawn().await;
        let mut client_c = c.client().await;
        let err = client_c
            .join(&invite)
            .await
            .expect_err("the same invite must not enroll a second node");

        match err {
            Error::Rejected { node, .. } => assert_eq!(node, a.id()),
            other => panic!("expected Rejected by A, got {other:?}"),
        }

        let network_c = client_c.network().await.expect("network on C");
        assert_eq!(network_c.network, None, "C joined nothing: {network_c:?}");
        assert!(
            network_c.members.is_empty(),
            "C has no members: {network_c:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offline_member_stays_a_member() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A");

        let mut client_a = a.client().await;

        let b_id = b.id();
        let b_offline = b.stop().await;

        let network_a = client_a.network().await.expect("network on A");
        assert!(network_a.is_member(b_id), "B is offline but still trusted");
        let member = network_a.member(b_id).expect("A keeps a record for B");
        assert_eq!(
            member.connection, None,
            "no link can be open to a node that is not running: {member:?}"
        );

        let b = b_offline.start().await;
        let network_a = client_a.network().await.expect("network on A");
        assert!(
            network_a.is_member(b.id()),
            "A should still list B: {network_a:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ping_shows_the_link_as_direct() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A");

        let mut client_a = a.client().await;

        client_a.ping(b.id()).await.expect("A dials B to ping it");

        let network_a = client_a.network().await.expect("network on A");
        let member = network_a.member(b.id()).expect("B is a member");
        assert_eq!(
            member.connection,
            Some(Route::Direct),
            "link to B: {member:?}",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_stops_answering_is_not_reported() {
    bounded(async {
        let a = spawn_changing_config(|config| config.ping_limit = PING_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A");

        let mut client_a = a.client().await;
        let b_id = b.id();

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match client_a.ping(b_id).await {
                Ok(_) => break,
                Err(Error::Timeout { .. } | Error::Unreachable { .. })
                    if std::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(err) => panic!("A dials B to ping it: {err:?}"),
            }
        }
        let network_a = client_a.network().await.expect("network on A");
        assert_eq!(
            network_a.member(b_id).expect("B is a member").connection,
            Some(Route::Direct),
            "a link that just answered: {network_a:?}",
        );

        let _b_offline = b.stop().await;

        let err = client_a
            .ping(b_id)
            .await
            .expect_err("B is not running any more");
        assert!(
            matches!(err, Error::Unreachable { .. }),
            "expected Unreachable for B, got {err:?}",
        );

        let network_a = client_a.network().await.expect("network on A");
        let member = network_a.member(b_id).expect("B is still a member");
        assert_eq!(
            member.connection, None,
            "a dial that got no answer leaves no link to report: {member:?}",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_node_learns_a_join_it_missed_without_a_command() {
    bounded(async {
        let a = spawn_changing_config(|config| config.announce_timeout = ANNOUNCE_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A");

        let mut client_a = a.client().await;

        let b_offline = b.stop().await;

        let c = TestNode::spawn().await;
        let c_invite = issue(&a).await;
        let mut client_c = c.client().await;
        client_c.join(&c_invite).await.expect("C joins");

        let network_a = client_a.network().await.expect("network on A");
        assert!(
            network_a.is_member(c.id()),
            "A admitted C, so A is the member holding what B needs: {network_a:?}",
        );

        let b = b_offline.start().await;
        let mut client_b = b.client().await;
        let network_b = until_network(&mut client_b, "B learns about C", |network| {
            network.is_member(c.id())
        })
        .await;

        let network_a = client_a.network().await.expect("network on A");
        assert_eq!(
            network_b.network, network_a.network,
            "B is in the same network as A"
        );
        assert!(
            network_b.is_member(c.id()),
            "B should have learned about C from A: {network_b:?}"
        );
        assert_eq!(network_b.members.len(), 2, "B lists A and C: {network_b:?}");

        let pong = client_b
            .ping(c.id())
            .await
            .expect("B can dial C on the addresses the sync carried");
        assert!(pong.rtt > Duration::ZERO, "{pong:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connected_trio_holds_the_connections_a_leave_is_told_over() {
    bounded(async {
        let (a, b, c, mut client_a, mut client_b, mut client_c) = connected_trio().await;

        let held = |network: &Network, member: NodeId| {
            network.member(member).and_then(|member| member.connection)
        };

        let network_c = client_c.network().await.expect("network on C");
        for member in [a.id(), b.id()] {
            assert_eq!(
                held(&network_c, member),
                Some(Route::Direct),
                "C holds a connection to {member:?}: {network_c:?}",
            );
        }

        let network_a = client_a.network().await.expect("network on A");
        for member in [b.id(), c.id()] {
            assert_eq!(
                held(&network_a, member),
                Some(Route::Direct),
                "A holds a connection to {member:?}: {network_a:?}",
            );
        }

        let network_b = client_b.network().await.expect("network on B");
        for member in [a.id(), c.id()] {
            assert_eq!(
                held(&network_b, member),
                Some(Route::Direct),
                "B holds a connection to {member:?}: {network_b:?}",
            );
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn leave_removes_the_node_everywhere() {
    bounded(async {
        let (_a, _b, c, mut client_a, mut client_b, mut client_c) = connected_trio().await;

        client_c.leave().await.expect("C leaves");

        let network_c = client_c.network().await.expect("network on C");
        assert_eq!(network_c.network, None, "C left: {network_c:?}");
        assert!(
            network_c.members.is_empty(),
            "C has no members left: {network_c:?}"
        );

        let network_a = client_a.network().await.expect("network on A");
        assert!(
            !network_a.is_member(c.id()),
            "A should have dropped C: {network_a:?}"
        );
        assert_eq!(network_a.members.len(), 1, "A lists only B: {network_a:?}");

        let network_b = client_b.network().await.expect("network on B");
        assert!(
            !network_b.is_member(c.id()),
            "B should have dropped C: {network_b:?}"
        );

        let err = client_a
            .ping(c.id())
            .await
            .expect_err("C is no longer a member of A's network");
        match err {
            Error::NotMember { node } => assert_eq!(node, c.id()),
            other => panic!("expected NotMember for C, got {other:?}"),
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn leave_without_a_network_is_refused() {
    bounded(async {
        let a = TestNode::spawn().await;
        let mut client_a = a.client().await;

        let err = client_a
            .leave()
            .await
            .expect_err("A is in no network, so there is nothing to leave");

        match err {
            Error::NotInNetwork => {}
            other => panic!("expected NotInNetwork, got {other:?}"),
        }

        let network_a = client_a.network().await.expect("network on A");
        assert_eq!(network_a, Network::default(), "{network_a:?}");
        let _invite = issue(&a).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_member_list_does_not_re_add_a_member_that_left() {
    bounded(async {
        let (a, b, c, mut client_a, _client_b, mut client_c) = joined_trio().await;

        let b_offline = b.stop().await;

        client_c.leave().await.expect("C leaves while B is offline");

        let network_a = client_a.network().await.expect("network on A");
        assert!(
            !network_a.is_member(c.id()),
            "A records the removal: {network_a:?}"
        );

        let b = b_offline.start().await;
        let mut client_b = b.client().await;
        client_b.ping(a.id()).await.expect("B syncs with A");

        let network_a = client_a.network().await.expect("network on A");
        let network_b = client_b.network().await.expect("network on B");
        assert!(
            !network_a.is_member(c.id()),
            "A keeps C removed: {network_a:?}"
        );
        assert!(
            !network_b.is_member(c.id()),
            "B's older list must not re-add C: {network_b:?}"
        );

        let err = client_b
            .ping(c.id())
            .await
            .expect_err("C left, so B must not dial it");
        match err {
            Error::NotMember { node } => assert_eq!(node, c.id()),
            other => panic!("expected NotMember for C, got {other:?}"),
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_left_can_join_again() {
    bounded(async {
        let (a, b, c, mut client_a, mut client_b, mut client_c) = joined_trio().await;

        client_c.leave().await.expect("C leaves");

        let invite = issue(&a).await;
        client_c.join(&invite).await.expect("C joins again");

        let network_c = client_c.network().await.expect("network on C");
        let network = network_c.network.expect("C is in a network again");
        assert_eq!(network_c.members.len(), 2, "C lists A and B: {network_c:?}");

        let network_a = client_a.network().await.expect("network on A");
        assert!(
            network_a.is_member(c.id()),
            "A lists C again: {network_a:?}"
        );

        let network_b = client_b.network().await.expect("network on B");
        assert!(
            network_b.is_member(c.id()),
            "B lists C again: {network_b:?}"
        );
        assert_eq!(
            network_b.network,
            Some(network),
            "the same network, not a new one"
        );

        assert!(network_b.member(c.id()).is_some(), "B has a record for C");
        client_c
            .ping(b.id())
            .await
            .expect("C can reach B again after rejoining");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ping_returns_once_both_sides_have_synced() {
    bounded(async {
        let (a_config, a_id, a_dir) = keyed_config();
        let x = EndpointAddr::new(SecretKey::generate().public());
        let y = EndpointAddr::new(SecretKey::generate().public());
        let network = NetworkId::generate();

        let (b_config, b_dir) = crate::common::temp_config();
        let a_addr = EndpointAddr::new(EndpointId::from(a_id));
        write_record(
            &b_config,
            2,
            Some(network),
            &[
                record_entry(&a_addr, Status::Joined, 1, a_id),
                record_entry(&x, Status::Joined, 2, a_id),
            ],
        );
        let b = TestNode::spawn_in(b_config, b_dir).await;

        write_record(
            &a_config,
            3,
            Some(network),
            &[
                record_entry(&b.addr(), Status::Joined, 1, b.id()),
                record_entry(&y, Status::Joined, 3, b.id()),
            ],
        );
        let a = TestNode::spawn_in(a_config, a_dir).await;

        let mut client_a = a.client().await;
        client_a.ping(b.id()).await.expect("A pings B");

        let network_a = client_a.network().await.expect("network on A");
        assert!(
            network_a.is_member(NodeId::from(x.id)),
            "A merged B's state before its ping returned: {network_a:?}",
        );

        let network_b = b.client().await.network().await.expect("network on B");
        assert!(
            network_b.is_member(NodeId::from(y.id)),
            "and B merged A's before answering it: {network_b:?}",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_in_no_network_is_recorded_as_left() {
    bounded(async {
        let (b_config, b_dir) = crate::common::temp_config();
        write_record(&b_config, 30, None, &[]);
        let b = TestNode::spawn_in(b_config, b_dir).await;

        expect_recorded_as_left(b).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_in_another_network_is_recorded_as_left() {
    bounded(async {
        let (a_config, a_id, a_dir) = keyed_config();

        let (b_config, b_dir) = crate::common::temp_config();
        let a_addr = EndpointAddr::new(EndpointId::from(a_id));
        write_record(
            &b_config,
            30,
            Some(NetworkId::generate()),
            &[record_entry(&a_addr, Status::Joined, 1, a_id)],
        );
        let b = TestNode::spawn_in(b_config, b_dir).await;

        let network = NetworkId::generate();
        write_record(
            &a_config,
            1,
            Some(network),
            &[record_entry(&b.addr(), Status::Joined, 1, b.id())],
        );
        let a = TestNode::spawn_in(a_config, a_dir).await;

        expect_a_records_left(&a, &b).await;
    })
    .await;
}

async fn expect_recorded_as_left(b: TestNode) {
    let (config, _network, dir) = seeded_config(&[b.addr()]);
    let a = TestNode::spawn_in(config, dir).await;

    expect_a_records_left(&a, &b).await;
}

async fn expect_a_records_left(a: &TestNode, b: &TestNode) {
    let mut client_a = a.client().await;

    until_network(&mut client_a, "A stops listing B", |network| {
        !network.is_member(b.id())
    })
    .await;

    let b_counter = read_record(&b.config)["counter"]
        .as_u64()
        .expect("B kept its counter");
    assert!(b_counter > 30, "B stamped its answer above its counter");

    let record = read_record(&a.config);
    let entry = record["nodes"]
        .as_array()
        .expect("a node list")
        .iter()
        .find(|entry| entry["id"].as_str() == Some(b.id().to_string().as_str()))
        .unwrap_or_else(|| panic!("A keeps a removal marker for B: {record}"));
    assert_eq!(entry["change"]["status"].as_str(), Some("left"), "{record}");
    assert_eq!(
        entry["change"]["stamp"].as_u64(),
        Some(b_counter),
        "at B's counter: {record}"
    );
    assert_eq!(
        entry["change"]["by"].as_str(),
        Some(b.id().to_string().as_str()),
        "recorded by B, the only node that can say it: {record}",
    );

    let err = client_a
        .ping(b.id())
        .await
        .expect_err("B left, so A will not dial it again");
    assert!(matches!(err, Error::NotMember { .. }), "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_with_every_member_offline_succeeds() {
    bounded(async {
        let (a, b, c, _client_a, _client_b, mut client_c) = joined_trio().await;
        let b_id = b.id();
        let a_offline = a.stop().await;
        let _b_offline = b.stop().await;

        let started = std::time::Instant::now();
        client_c
            .leave()
            .await
            .expect("C leaves with nobody to tell");
        let took = started.elapsed();
        assert!(
            took < TRIO_ANNOUNCE_LIMIT + Duration::from_secs(1),
            "the members are told in parallel, each within the announcement limit: {took:?}",
        );
        let network_c = client_c.network().await.expect("network on C");
        assert_eq!(network_c, Network::default(), "C left: {network_c:?}");

        let a = a_offline.start().await;
        let mut client_a = a.client().await;
        let network_a = until_network(&mut client_a, "A records C's leave", |network| {
            !network.is_member(c.id())
        })
        .await;
        assert!(network_a.is_member(b_id), "and nothing else: {network_a:?}");

        let record = read_record(&a.config);
        let entry = node_entry(&record, c.id());
        assert_eq!(entry["change"]["status"].as_str(), Some("left"), "{record}");
        assert_eq!(
            entry["change"]["by"].as_str(),
            Some(c.id().to_string().as_str()),
            "recorded by C, from C's own answer: {record}",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_counter_survives_a_leave_and_a_restart() {
    bounded(async {
        let (a, _b, c, _client_a, _client_b, mut client_c) = connected_trio().await;
        let before = read_record(&c.config)["counter"]
            .as_u64()
            .expect("C has a counter");

        client_c.leave().await.expect("C leaves");
        drop(client_c);

        let a_record = read_record(&a.config);
        let left = node_entry(&a_record, c.id())["change"]["stamp"]
            .as_u64()
            .expect("A holds C's leave");
        assert!(left > before, "the leave took a new stamp: {a_record}");

        let record = read_record(&c.config);
        let after = record["counter"].as_u64().expect("C kept its counter");
        assert!(after >= left, "C's counter is past its own leave: {record}");
        assert!(record["network"].is_null(), "{record}");
        assert_eq!(record["nodes"], serde_json::json!([]), "{record}");

        let c = c.restart().await;
        let record = read_record(&c.config);
        assert_eq!(record["counter"].as_u64(), Some(after), "{record}");
        let network_c = c.client().await.network().await.expect("network on C");
        assert_eq!(network_c, Network::default(), "{network_c:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_left_can_be_invited_again_by_any_member() {
    bounded(async {
        let (a, b, c, mut client_a, mut client_b, mut client_c) = joined_trio().await;

        client_c.leave().await.expect("C leaves");
        assert!(
            !client_b
                .network()
                .await
                .expect("network on B")
                .is_member(c.id()),
            "B heard the leave",
        );

        let invite = issue(&b).await;
        client_c
            .join(&invite)
            .await
            .expect("C joins again through B");

        let network_c = client_c.network().await.expect("network on C");
        assert!(
            network_c.is_member(a.id()) && network_c.is_member(b.id()),
            "{network_c:?}"
        );

        let network_a = client_a.network().await.expect("network on A");
        assert!(
            network_a.is_member(c.id()),
            "A takes B's announcement of the new join over the leave it heard: {network_a:?}",
        );

        client_c.ping(a.id()).await.expect("C reaches A again");
        client_a.ping(c.id()).await.expect("and A reaches C");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_node_that_missed_a_leave_stops_listing_the_leaver() {
    bounded(async {
        let (a, b, c, _client_a, _client_b, mut client_c) = joined_trio().await;

        let b_offline = b.stop().await;
        client_c.leave().await.expect("C leaves while B is offline");

        let b = b_offline.start().await;
        let mut client_b = b.client().await;
        let network_b = until_network(&mut client_b, "B drops C", |network| {
            !network.is_member(c.id())
        })
        .await;
        assert!(network_b.is_member(a.id()), "B keeps A: {network_b:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_whose_address_changed_is_updated_after_a_sync() {
    bounded(async {
        let network = NetworkId::generate();
        let (mut a_config, a_id, a_dir) = keyed_config();
        let (b_config, b_id, b_dir) = keyed_config();
        a_config.announce_timeout = ANNOUNCE_LIMIT;

        let stale = EndpointAddr::from_parts(
            EndpointId::from(b_id),
            [TransportAddr::Ip(std::net::SocketAddr::from((
                std::net::Ipv4Addr::LOCALHOST,
                9,
            )))],
        );
        write_record(
            &a_config,
            1,
            Some(network),
            &[record_entry(&stale, Status::Joined, 1, a_id)],
        );
        let a = TestNode::spawn_in(a_config, a_dir).await;

        write_record(
            &b_config,
            1,
            Some(network),
            &[record_entry(&a.addr(), Status::Joined, 1, a_id)],
        );
        let b = TestNode::spawn_in(b_config, b_dir).await;
        let b_addrs = serde_json::to_value(&b.addr().addrs).expect("addresses as JSON");

        let deadline = Instant::now() + crate::common::SETTLE_TIMEOUT;
        let entry = loop {
            let record = read_record(&a.config);
            let entry = node_entry(&record, b.id()).clone();
            if entry["addr"]["addrs"] == b_addrs {
                break entry;
            }
            assert!(
                Instant::now() < deadline,
                "A still has B's old address: {record}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(
            entry["addr"]["stamp"].as_u64() > Some(1),
            "stamped above the address it replaced: {entry}",
        );

        let a = a.restart().await;
        a.client()
            .await
            .ping(b.id())
            .await
            .expect("A reaches B on the address B's sync carried");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invite_issued_before_leaving_is_refused_after_it() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        let invite_b = issue(&a).await;
        b.client().await.join(&invite_b).await.expect("B joins A");

        let invite = issue(&a).await;
        let mut client_a = a.client().await;
        client_a.leave().await.expect("A leaves");
        assert!(
            !a.node.holds_invite(invite.secret()),
            "the code went with the network"
        );

        let c = TestNode::spawn().await;
        let mut client_c = c.client().await;
        let err = client_c
            .join(&invite)
            .await
            .expect_err("the code was retired by the leave");
        match err {
            Error::Rejected { node, .. } => assert_eq!(node, a.id()),
            other => panic!("expected A to refuse the code, got {other:?}"),
        }

        let network_a = client_a.network().await.expect("network on A");
        assert_eq!(
            network_a,
            Network::default(),
            "no new network on A: {network_a:?}"
        );
        let network_c = client_c.network().await.expect("network on C");
        assert_eq!(
            network_c,
            Network::default(),
            "and none on C: {network_c:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_in_no_network_dials_nobody_when_it_starts() {
    bounded(async {
        let in_network = CountingMember::default();
        let s = Peer::bind_member(in_network.clone()).await;
        let in_none = CountingMember::default();
        let t = Peer::bind_member(in_none.clone()).await;

        let (config, _network, dir) = seeded_config(&[s.addr()]);
        let _a = TestNode::spawn_in(config, dir).await;

        let (config, dir) = crate::common::temp_config();
        write_record(
            &config,
            1,
            None,
            &[record_entry(&t.addr(), Status::Joined, 1, t.id())],
        );
        let _b = TestNode::spawn_in(config, dir).await;

        let deadline = Instant::now() + crate::common::SETTLE_TIMEOUT;
        while in_network.hellos() == 0 {
            assert!(Instant::now() < deadline, "A never synced with its member");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert_eq!(
            in_none.count(),
            0,
            "B, in no network, dialled its record's node"
        );

        s.close().await;
        t.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn starting_does_not_wait_for_the_sync_it_starts() {
    bounded(async {
        let silent = Peer::bind_member(SilentMemberHandler).await;
        let (config, _network, dir) = seeded_config(&[silent.addr()]);

        let started = Instant::now();
        let a = TestNode::spawn_in(config, dir).await;
        let network = a.client().await.network().await.expect("network on A");
        let took = started.elapsed();

        assert!(network.is_member(silent.id()), "{network:?}");
        assert!(
            took < Duration::from_secs(2),
            "starting waited {took:?} for a member that never answers",
        );

        a.stop().await;
        silent.close().await;
    })
    .await;
}

fn node_entry(record: &serde_json::Value, node: NodeId) -> &serde_json::Value {
    record["nodes"]
        .as_array()
        .expect("a node list")
        .iter()
        .find(|entry| entry["id"].as_str() == Some(node.to_string().as_str()))
        .unwrap_or_else(|| panic!("no entry for {node}: {record}"))
}
