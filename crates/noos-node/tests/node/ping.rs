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

use std::time::Duration;

use noos_node::{Client, Error};

use crate::common::{TestNode, bounded, issue, joined_trio, stranger};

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
    .await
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
    .await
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
    .await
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
    .await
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
    .await
}
