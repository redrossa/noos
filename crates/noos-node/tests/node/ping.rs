//! Ping: a member answers with a [`noos_node::Pong`]; anyone this node does not trust
//! is refused before anything is sent over the network.

use std::time::Duration;

use noos_node::{Client, Error};

use crate::common::{TestNode, stranger};

/// A and B, already members of each other's network, with a client for each.
async fn joined_pair() -> (TestNode, TestNode, Client, Client) {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;

    let mut client_a = a.client().await;
    let invite = client_a.invite().await.expect("A issues an invite");

    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins A's network");

    (a, b, client_a, client_b)
}

#[tokio::test(flavor = "multi_thread")]
async fn ping_a_member_returns_a_pong() {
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
}

#[tokio::test(flavor = "multi_thread")]
async fn ping_a_node_that_is_not_a_member_is_refused() {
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
}

#[tokio::test(flavor = "multi_thread")]
async fn ping_an_unknown_node_id_is_refused() {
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
}
