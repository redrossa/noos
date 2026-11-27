//! Networks: who is a member of what, how members learn about each other, and what
//! leaving does.
//!
//! Membership belongs to the network, not to the pair of nodes that met: a node that was
//! invited by A must list the members A invited too, and it must reach them without ever
//! having held one of their invites.
//!
//! Every test here runs nodes, so every body runs inside [`bounded`], which gives it
//! [`TEST_TIMEOUT`] to finish in: a node that never answers then fails the test with a
//! reason instead of holding the whole run open.
//!
//! What a member does *not* do here is dial another member to exchange their member lists,
//! which is why the one scenario where a member catches up that way says so with `todo!()`:
//! what these tests dial a member for is a ping, and a ping reports a link rather than trading
//! lists.
//!
//! [`bounded`]: crate::common::bounded
//! [`TEST_TIMEOUT`]: crate::common::TEST_TIMEOUT
//! [`Client::ping`]: noos_node::Client::ping
//! [`ping`]: crate::ping

use std::time::{Duration, Instant};

use noos_node::{Client, Error, Member, Network, NetworkId, NodeId, Route};

use crate::common::{TestNode, bounded, issue, joined_trio, spawn_changing_config, stranger};

/// A network ID a test can write into a record by hand.
const STORED_NET_HEX: &str = "0f1e2d3c4b5a69780f1e2d3c4b5a6978";

/// How long a node running in a test may wait for one member to take an announcement.
///
/// The default is 5 seconds, which is the right order of magnitude for a member reached
/// through a relay and useless for a test that wants to know what one unreachable member
/// costs a join.
const ANNOUNCE_LIMIT: Duration = Duration::from_millis(200);

/// How long a node running in these tests may take over one ping.
///
/// Only the tests that dial a member they know is not there need it: the default is 10
/// seconds, and a test that waits that long is testing the wait rather than what the node
/// says about it.
const PING_LIMIT: Duration = Duration::from_millis(200);

/// A node in no network reports nothing, and reading it that way creates no record: the
/// file's absence is what "in no network" means.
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

        // Reporting is reading, not writing.
        assert!(
            !a.config.network_path().exists(),
            "a node in no network must leave {} absent",
            a.config.network_path().display(),
        );
    })
    .await
}

/// The record on disk is what a node reports, not something the run made up: one node
/// writes the file and the next one reads it, so it is written here by hand, in the
/// shape `noos-node` writes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_on_disk_is_what_a_node_reports() {
    bounded(async {
        let known: NetworkId = STORED_NET_HEX.parse().expect("a network ID");
        let member = stranger();

        let stopped = TestNode::spawn().await.stop().await;
        let record = stopped.config.network_path();
        let written = format!(
            r#"{{
  "version": 1,
  "network": "{known}",
  "members": [{{ "id": "{member}", "addrs": [{{ "Ip": "127.0.0.1:44300" }}] }}]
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
            "and its member, with no link claimed: nothing has dialled it: {network_a:?}",
        );

        // Reading the record to answer a request did not rewrite it.
        assert_eq!(
            std::fs::read_to_string(&record).expect("read the record"),
            written,
            "{} must be as it was left",
            record.display(),
        );
    })
    .await
}

/// A record this node cannot read stops it from starting, rather than being quietly
/// dropped: a node that started over would stop trusting members it had.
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
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn invite_and_join_makes_one_network_with_both_members() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        // A invites, and holds the invite open while B joins with the ticket.
        let invite = issue(&a).await;

        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A's network");

        let mut client_a = a.client().await;

        // Neither node was in a network before, so this one formed with both in it, and
        // both store the same network ID.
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

        // A node is not a member of its own network.
        assert!(!network_a.is_member(a.id()), "A must not list itself");
        assert_eq!(network_a.members.len(), 1, "A lists only B: {network_a:?}");
    })
    .await
}

/// Members learn about each other by being told, and it is the *inviter* that tells them:
/// A invited B and then C, and C's join has to leave B knowing about C.
///
/// A joiner cannot be the one to announce itself, because it reaches only the node that
/// invited it — C has an invite from A and nothing at all from B, and B has never seen C.
/// So the joiner learns the network from the answer, and the members learn the joiner from
/// an announcement that has to reach them before the joiner is told the network is whole.
#[tokio::test(flavor = "multi_thread")]
async fn every_member_lists_every_other_member() {
    bounded(async {
        // A invited B, then A invited C. B and C never met each other.
        let (_a, b, c, mut client_a, mut client_b, mut client_c) = joined_trio().await;

        let network_a = client_a.network().await.expect("network on A");
        let network_b = client_b.network().await.expect("network on B");
        let network_c = client_c.network().await.expect("network on C");

        // One network, not three pairwise agreements.
        let network = network_a.network.expect("A formed a network");
        assert_eq!(network_b.network, Some(network), "B: {network_b:?}");
        assert_eq!(network_c.network, Some(network), "C: {network_c:?}");

        // C lists B, though C never held an invite from B, and the other way round: B was
        // told about C by A, and C was told about B by A's member list.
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
    .await
}

/// A member that did not form the network may invite, and the node it invites joins the
/// network it was invited to.
///
/// Seen from the other end, this is an announcement arriving: A lists D, a node A has
/// never met and never invited, because B — which A told about C, and which therefore has
/// a member list worth passing on — told A about D.
#[tokio::test(flavor = "multi_thread")]
async fn any_member_can_invite() {
    bounded(async {
        // B did not form this network, and it may invite anyway.
        let (a, b, _c, mut client_a, _client_b, _client_c) = joined_trio().await;

        let invite = issue(&b).await;
        let d = TestNode::spawn().await;
        let mut client_d = d.client().await;
        client_d.join(&invite).await.expect("D joins on B's invite");

        let network_a = client_a.network().await.expect("network on A");
        let network_d = client_d.network().await.expect("network on D");

        // D joined the network it was invited to, not a new one of its own.
        assert_eq!(network_d.network, network_a.network, "D joined B's network");

        // A never met D: it learned about it from B's announcement.
        assert!(
            network_a.is_member(d.id()),
            "A should list D: {network_a:?}"
        );
        assert_eq!(
            network_a.members.len(),
            3,
            "A lists B, C and D: {network_a:?}"
        );

        // And D learned the whole network from B, not only B.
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
    .await
}

/// A member that is not running does not hold a join up, and costs it very little.
///
/// The inviter tells every member it has, in parallel, and answers the joiner once each of
/// those has been acknowledged or has run out of time. Without that limit, a join waits
/// for iroh to give up dialling a node that is not there — the client's own 30 seconds —
/// so a member that is offline would make every join to this node slow.
///
/// Being unreachable is not being gone: B is still a member of A's network, and C was told
/// about it, because membership is stored rather than observed.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_is_not_held_up_by_a_member_that_is_not_running() {
    bounded(async {
        // A is the node doing the announcing, so it is A that gets the short limit.
        let a = spawn_changing_config(|config| config.announce_timeout = ANNOUNCE_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite_b = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite_b).await.expect("B joins A");
        let b_id = b.id();

        // B is offline while C joins: A has one member to tell, and cannot.
        let _b_offline = b.stop().await;

        let c = TestNode::spawn().await;
        let invite_c = issue(&a).await;
        let mut client_c = c.client().await;

        let started = Instant::now();
        client_c
            .join(&invite_c)
            .await
            .expect("C joins while the other member is offline");
        let took = started.elapsed();

        assert!(
            took < Duration::from_secs(2),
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
    .await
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

        // C is in no network, so its invite is a real offer to form one; B simply cannot
        // take it while it is already in one.
        let c_invite = issue(&c).await;
        let mut client_c = c.client().await;

        let err = client_b
            .join(&c_invite)
            .await
            .expect_err("a node is in at most one network");
        match err {
            // Reported by this node about itself, naming the network it is already in.
            Error::AlreadyInNetwork { network: got } => assert_eq!(got, network),
            other => panic!("expected AlreadyInNetwork, got {other:?}"),
        }

        // The inviter was never contacted, so its state is untouched.
        let network_c = client_c.network().await.expect("network on C");
        assert_eq!(
            network_c.network, None,
            "C is still in no network: {network_c:?}"
        );
        assert!(
            network_c.members.is_empty(),
            "C has no members: {network_c:?}"
        );

        // And B is still exactly where it was.
        let network_b = client_b.network().await.expect("network on B");
        assert_eq!(network_b.network, Some(network));
        assert!(
            network_b.is_member(a.id()),
            "B still lists A: {network_b:?}"
        );
        assert_eq!(network_b.members.len(), 1, "B lists only A: {network_b:?}");
    })
    .await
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

        // A third node presenting the same ticket is refused: the secret is spent.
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

        // C is in nothing.
        let network_c = client_c.network().await.expect("network on C");
        assert_eq!(network_c.network, None, "C joined nothing: {network_c:?}");
        assert!(
            network_c.members.is_empty(),
            "C has no members: {network_c:?}"
        );
    })
    .await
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

        // Nothing answers B, yet B is still a member: membership is stored, not observed.
        let network_a = client_a.network().await.expect("network on A");
        assert!(network_a.is_member(b_id), "B is offline but still trusted");
        let member = network_a.member(b_id).expect("A keeps a record for B");
        assert_eq!(
            member.connection, None,
            "no link can be open to a node that is not running: {member:?}"
        );

        // And it is still a member when B comes back.
        let b = b_offline.start().await;
        let network_a = client_a.network().await.expect("network on A");
        assert!(
            network_a.is_member(b.id()),
            "A should still list B: {network_a:?}"
        );
    })
    .await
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
        // These nodes run with NetworkMode::LocalOnly, which has no relays at all, so a
        // link that exists is a direct one.
        assert_eq!(
            member.connection,
            Some(Route::Direct),
            "link to B: {member:?}",
        );
    })
    .await
}

/// A link is reported while a dial says it is there, not afterwards.
///
/// A route is what a dial saw, so a member whose last dial got no answer has no link to
/// report even though it is still a member: the record says who is trusted, and nothing in it
/// says who is reachable.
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

        client_a.ping(b_id).await.expect("A dials B to ping it");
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
    .await
}

/// The member-list exchange a member that was offline needs.
///
/// A missed an announcement because B was not running when C joined, and B's own copy of the
/// member list cannot fix that from inside: only a member that *has* C can tell B about it. So
/// this is what has to happen when two members meet — exchange the lists for the network ID they
/// share and merge them — and it is written down here as a test rather than as a plan.
#[tokio::test(flavor = "multi_thread")]
async fn an_offline_member_learns_a_join_it_missed() {
    bounded(async {
        // A has a member it will not reach, so it gets an announcement limit a test can
        // afford: the point here is what B learns later, not how long A waits for B now.
        let a = spawn_changing_config(|config| config.announce_timeout = ANNOUNCE_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A");

        let mut client_a = a.client().await;

        // B is offline while A invites C, so B cannot hear about it.
        let b_offline = b.stop().await;

        let c = TestNode::spawn().await;
        let c_invite = issue(&a).await;
        let mut client_c = c.client().await;
        client_c.join(&c_invite).await.expect("C joins");

        // B comes back, and holds exactly what it was told: C never reached it, and nothing
        // has told B anything since. A is the one member here that knows C at all.
        let b = b_offline.start().await;
        let mut client_b = b.client().await;

        let network_a = client_a.network().await.expect("network on A");
        assert!(
            network_a.is_member(c.id()),
            "A admitted C, so A is the member holding what B needs: {network_a:?}",
        );

        let network_b = client_b.network().await.expect("network on B");
        assert!(
            !network_b.is_member(c.id()),
            "B missed the announcement and nothing has told it since: {network_b:?}",
        );

        // Everything after this is what a member meeting another member has to do for B to
        // catch up, and no member does it yet.
        catch_up(&mut client_b, a.id()).await;

        let network_a = client_a.network().await.expect("network on A");
        let network_b = client_b.network().await.expect("network on B");
        assert_eq!(
            network_b.network, network_a.network,
            "B is in the same network as A"
        );
        assert!(
            network_b.is_member(c.id()),
            "B should have learned about C from A: {network_b:?}"
        );
        assert_eq!(network_b.members.len(), 2, "B lists A and C: {network_b:?}");

        // A member list has to carry addresses too: with no lookup service, B could
        // otherwise only ever reach the member it happened to sync from.
        let pong = client_b
            .ping(c.id())
            .await
            .expect("B can dial C on the addresses the sync carried");
        assert!(pong.rtt > Duration::ZERO, "{pong:?}");
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn leave_removes_the_node_everywhere() {
    bounded(async {
        let (_a, _b, c, mut client_a, mut client_b, mut client_c) = joined_trio().await;

        client_c.leave().await.expect("C leaves");

        // C forgets the network entirely: no ID, no members.
        let network_c = client_c.network().await.expect("network on C");
        assert_eq!(network_c.network, None, "C left: {network_c:?}");
        assert!(
            network_c.members.is_empty(),
            "C has no members left: {network_c:?}"
        );

        // The members C could reach heard the announcement.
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

        // So A will not even try to reach C any more.
        let err = client_a
            .ping(c.id())
            .await
            .expect_err("C is no longer a member of A's network");
        match err {
            Error::NotMember { node } => assert_eq!(node, c.id()),
            other => panic!("expected NotMember for C, got {other:?}"),
        }
    })
    .await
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

        // Nothing changed, and a node in no network can still invite: that is how a
        // network forms.
        let network_a = client_a.network().await.expect("network on A");
        assert_eq!(network_a, Network::default(), "{network_a:?}");
        let _invite = issue(&a).await;
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_member_list_does_not_re_add_a_member_that_left() {
    bounded(async {
        let (a, b, c, mut client_a, _client_b, mut client_c) = joined_trio().await;

        // B is offline, so its copy of the member list is about to go out of date.
        let b_offline = b.stop().await;

        client_c.leave().await.expect("C leaves while B is offline");

        let network_a = client_a.network().await.expect("network on A");
        assert!(
            !network_a.is_member(c.id()),
            "A records the removal: {network_a:?}"
        );

        // B still holds C as a member. A plain merge of the two lists would re-add it.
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

        // Which is also what B's own decisions reflect: it will not reach for C.
        let err = client_b
            .ping(c.id())
            .await
            .expect_err("C left, so B must not dial it");
        match err {
            Error::NotMember { node } => assert_eq!(node, c.id()),
            other => panic!("expected NotMember for C, got {other:?}"),
        }
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_left_can_join_again() {
    bounded(async {
        let (a, b, c, mut client_a, mut client_b, mut client_c) = joined_trio().await;

        client_c.leave().await.expect("C leaves");

        // Any member can invite the node that left, and this new join must beat the
        // removal marker the network still keeps.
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

        // B was reachable when C rejoined, and must take the new membership over its own
        // removal marker.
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

        // Leaving did not change who C is, so C is still dialled by the ID the network
        // already had for it.
        assert!(network_b.member(c.id()).is_some(), "B has a record for C");
        client_c
            .ping(b.id())
            .await
            .expect("C can reach B again after rejoining");
    })
    .await
}

/// What two members meeting have to do for one of them to catch up: dial each other, and
/// exchange the member lists they hold for the network ID they share, merging them.
///
/// No member does this yet, which is the gap [`an_offline_member_learns_a_join_it_missed`] is
/// written for: an announcement reaches the members that were reachable at the time of a join,
/// and nothing else reaches a member that was not. When the exchange exists, this is the call
/// that makes the rest of that test pass.
///
/// [`an_offline_member_learns_a_join_it_missed`]: crate::network::an_offline_member_learns_a_join_it_missed
async fn catch_up(_client: &mut Client, _member: NodeId) {
    todo!("members that dial each other do not exchange their member lists")
}
