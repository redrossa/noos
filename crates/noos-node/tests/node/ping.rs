//! Ping: a member answers with a [`noos_node::Pong`]; anyone this node does not trust
//! is refused before anything is sent over the network.
//!
//! The last two tests are the reachability half of the scenarios in [`network`]: a member
//! list is only worth having if the node holding it can dial the members it names,
//! including the ones it was merely told about. They live here because what they need is
//! [`Client::ping`], not a different kind of membership.
//!
//! [`network`]: crate::network
//! [`Client::ping`]: noos_node::Client::ping

use std::time::{Duration, Instant};

use noos_node::{Client, Error, NetworkId, Route};

use crate::common::{
    Status, TestNode, bounded, issue, joined_trio, record_entry, seeded_config,
    spawn_changing_config, stranger, temp_config, write_record,
};
use crate::protocols::{Peer, SilentMemberHandler};

/// How long a node running in these tests may take over one ping.
///
/// The default is 10 seconds, which is the right order of magnitude for a member reached
/// through a relay and useless for a test that wants to know what a member that is not
/// there, or not answering, costs.
const PING_LIMIT: Duration = Duration::from_millis(300);

/// A and B, already members of each other's network, with a client for each.
async fn joined_pair() -> (TestNode, TestNode, Client, Client) {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;

    // The invite is held open while B joins with it, because that is what keeps it valid.
    let invite = issue(&a).await;

    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins A's network");

    let client_a = a.client().await;

    (a, b, client_a, client_b)
}

#[tokio::test(flavor = "multi_thread")]
async fn ping_a_member_returns_a_pong() {
    bounded(async {
        let (a, b, mut client_a, mut client_b) = joined_pair().await;

        let pong = client_a.ping(b.id()).await.expect("A pings B");
        assert!(
            pong.rtt > Duration::ZERO,
            "a pong must carry a measured round-trip time",
        );
        assert!(
            pong.rtt < Duration::from_secs(5),
            "two nodes on one host: {pong:?}"
        );

        // The link works in both directions: B dials A too.
        let pong = client_b.ping(a.id()).await.expect("B pings A");
        assert!(pong.rtt < Duration::from_secs(5), "{pong:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ping_a_node_that_is_not_a_member_is_refused() {
    bounded(async {
        let (_a, _b, mut client_a, _client_b) = joined_pair().await;

        // C is running, but never joined A's network.
        let c = TestNode::spawn().await;

        let err = client_a
            .ping(c.id())
            .await
            .expect_err("C is not a member of A");

        match err {
            Error::NotMember { node } => assert_eq!(node, c.id()),
            other => panic!("expected NotMember for C, got {other:?}"),
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ping_an_unknown_node_id_is_refused() {
    bounded(async {
        let (_a, _b, mut client_a, _client_b) = joined_pair().await;

        let unknown = stranger();
        let err = client_a
            .ping(unknown)
            .await
            .expect_err("A has never met this node id");

        match err {
            Error::NotMember { node } => assert_eq!(node, unknown),
            other => panic!("expected NotMember for an unknown id, got {other:?}"),
        }
    })
    .await;
}

/// A member that is not running is an unreachable node, within the node's own limit on a
/// ping rather than whenever iroh gives up on the dial.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_member_is_unreachable() {
    bounded(async {
        let a = spawn_changing_config(|config| config.ping_limit = PING_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A");

        let mut client_a = a.client().await;
        let b_id = b.id();
        let _b_offline = b.stop().await;

        let started = Instant::now();
        let err = client_a
            .ping(b_id)
            .await
            .expect_err("nothing answers B any more");
        let took = started.elapsed();

        match err {
            Error::Unreachable { node, .. } => {
                assert_eq!(node, b_id, "the member that is not running");
            }
            other => panic!("expected Unreachable for a stopped member, got {other:?}"),
        }

        assert!(
            took < Duration::from_secs(2),
            "the node gave up on the dial after {took:?}, which is not its ping limit of \
             {PING_LIMIT:?} but iroh running out on it",
        );

        // Membership is stored rather than observed: B is still a member, and there is simply
        // no link to it.
        let network_a = client_a.network().await.expect("network on A");
        let member = network_a.member(b_id).expect("B is still a member");
        assert_eq!(member.connection, None, "{member:?}");
    })
    .await;
}

/// A failed ping must not make the node slow to stop.
///
/// The dial to a stopped member leaves a connection attempt that nothing will ever answer, and
/// iroh's close waits for every connection to confirm it closed, giving up on that one only
/// after about 3 s. Stopping a daemon (Ctrl+C, `kill`) after a failed ping would take that
/// long without a cap on the wait.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_ping_does_not_slow_down_shutdown() {
    bounded(async {
        let a = spawn_changing_config(|config| config.ping_limit = PING_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A");

        let b_id = b.id();
        let _b_offline = b.stop().await;
        a.client()
            .await
            .ping(b_id)
            .await
            .expect_err("nothing answers B any more");

        let started = Instant::now();
        let _a_stopped = a.stop().await;
        let took = started.elapsed();

        assert!(
            took < Duration::from_millis(1500),
            "A took {took:?} to shut down after a failed ping",
        );
    })
    .await;
}

/// A member dialled at a good address still refuses a ping when it does not list the pinger,
/// and that refusal reaches the person who asked as a refusal.
///
/// Membership going one way is a state a network gets into: an announcement that reached one
/// side and not the other. A node cannot invent a link to a member that will not talk to it,
/// so what it reports is what that member said.
///
/// B is in A's network here. A B in *no* network answers differently, "not in your network",
/// and A records it as having left: see the `network` tests.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_does_not_list_the_pinger_refuses_it() {
    bounded(async {
        // B is in the network A is in, and lists nobody; A's record names B. Both are
        // running, and B is exactly where A's record says it is.
        let network = NetworkId::generate();
        let (b_config, b_dir) = temp_config();
        write_record(&b_config, 1, Some(network), &[]);
        let b = TestNode::spawn_in(b_config, b_dir).await;

        let (config, dir) = temp_config();
        write_record(
            &config,
            1,
            Some(network),
            &[record_entry(&b.addr(), Status::Joined, 1, b.id())],
        );
        let a = TestNode::spawn_in(config, dir).await;

        let mut client_a = a.client().await;
        let err = client_a
            .ping(b.id())
            .await
            .expect_err("B does not list A, so B does not answer A's ping");

        match err {
            Error::Rejected { node, reason } => {
                assert_eq!(node, b.id(), "the node that refused");
                assert!(
                    reason.contains("not a member"),
                    "the refusal carries what the other node said about it: {reason:?}",
                );
            }
            other => panic!("expected Rejected from B, got {other:?}"),
        }

        // A refusal is a membership disagreement, not a removal: A still lists B, B was not
        // enrolled by being dialled, and nothing is reported as a link.
        let network_a = client_a.network().await.expect("network on A");
        let member = network_a.member(b.id()).expect("A still lists B");
        assert_eq!(member.connection, None, "{member:?}");

        let mut client_b = b.client().await;
        let network_b = client_b.network().await.expect("network on B");
        assert_eq!(network_b.network, Some(network), "{network_b:?}");
        assert!(
            network_b.members.is_empty(),
            "being pinged enrolled nobody: {network_b:?}",
        );
    })
    .await;
}

/// A pong names the link it travelled on. In `LocalOnly` there are no relays at all, so a
/// pong that arrived came to this node directly.
#[tokio::test(flavor = "multi_thread")]
async fn a_ping_reports_the_route_it_travelled() {
    bounded(async {
        let (_a, b, mut client_a, _client_b) = joined_pair().await;

        let pong = client_a.ping(b.id()).await.expect("A pings B");

        assert_eq!(
            pong.route,
            Route::Direct,
            "a node in LocalOnly has no relay to travel on: {pong:?}",
        );
        assert!(
            pong.rtt > Duration::ZERO,
            "a pong carries a measured time: {pong:?}"
        );
    })
    .await;
}

/// A member that takes the dial and answers nothing is a timeout, reported with the limit the
/// node waited out.
///
/// This is the case a dial failure cannot stand in for: the connection is there, so nothing
/// was refused, and only the node's own limit on the ping ends the wait. S is a bare endpoint
/// in A's record that holds the member protocol open and says nothing on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_answers_nothing_is_a_timeout() {
    bounded(async {
        let silent = Peer::bind_member(SilentMemberHandler).await;
        let (mut config, _network, dir) = seeded_config(&[silent.addr()]);
        config.ping_limit = PING_LIMIT;
        let a = TestNode::spawn_in(config, dir).await;

        let mut client_a = a.client().await;

        let started = Instant::now();
        let err = client_a
            .ping(silent.id())
            .await
            .expect_err("S answers nothing on the connection it accepted");
        let took = started.elapsed();

        match err {
            Error::Timeout { after } => assert_eq!(
                after, PING_LIMIT,
                "the node reports the limit it waited out, not the one its own client allowed",
            ),
            other => panic!("expected Timeout from a member that answers nothing, got {other:?}"),
        }

        assert!(
            took < Duration::from_secs(2),
            "the ping ended after {took:?}, with a node limit of {PING_LIMIT:?}",
        );

        silent.close().await;
    })
    .await;
}

/// Two members that never met, and never invited each other, can still reach each other.
///
/// A invited both, so C is in B's network by announcement and B is in C's by the member
/// list its join carried: neither has an address it got from the other directly. Reaching
/// across that is the point of a member list carrying addresses — A is not a middleman for
/// its own members.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_pings_a_member_it_never_met() {
    bounded(async {
        let (_a, b, _c, _client_a, _client_b, mut client_c) = joined_trio().await;

        let pong = client_c
            .ping(b.id())
            .await
            .expect("C pings B without going through A");
        assert!(pong.rtt > Duration::ZERO, "{pong:?}");
    })
    .await;
}

/// The members a joiner was only *listed* in an answer are members it can dial.
///
/// D joined on B's invite and was told about A by B. Asking A is what proves the address
/// travelled with the name rather than the name being a fact with no way to act on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_joiner_pings_a_member_its_inviter_only_listed() {
    bounded(async {
        let (a, b, _c, _client_a, _client_b, _client_c) = joined_trio().await;

        let invite = issue(&b).await;
        let d = TestNode::spawn().await;
        let mut client_d = d.client().await;
        client_d.join(&invite).await.expect("D joins on B's invite");

        let pong = client_d
            .ping(a.id())
            .await
            .expect("D pings A, a member it never met");
        assert!(pong.rtt > Duration::ZERO, "{pong:?}");
    })
    .await;
}
