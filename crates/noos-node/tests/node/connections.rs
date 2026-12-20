use std::time::Duration;

use noos_node::{
    Client, DEFAULT_ANNOUNCE_TIMEOUT, DEFAULT_IDLE_LIMIT, DEFAULT_PING_LIMIT, NodeId, Route,
};

use crate::common::{
    TestNode, bounded, issue, joined_trio, seeded_config, spawn_changing_config, until_held,
};
use crate::protocols::{CountingMember, Peer};

const IDLE: Duration = Duration::from_millis(300);

async fn joined_pair() -> (TestNode, TestNode) {
    joined_pair_with(IDLE).await
}

async fn joined_pair_with(idle: Duration) -> (TestNode, TestNode) {
    let a = spawn_changing_config(|config| config.idle_limit = idle).await;
    let b = spawn_changing_config(|config| config.idle_limit = idle).await;

    let invite = issue(&a).await;
    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins A's network");

    (a, b)
}

async fn link(client: &mut Client, member: NodeId) -> Option<Route> {
    let network = client.network().await.expect("network");

    network
        .member(member)
        .expect("the node keeps a record for its member")
        .connection
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ping_leaves_both_nodes_connected_to_each_other() {
    bounded(async {
        let (a, b) = joined_pair_with(DEFAULT_IDLE_LIMIT).await;
        let mut client_a = a.client().await;
        let mut client_b = b.client().await;

        assert_eq!(
            link(&mut client_a, b.id()).await,
            None,
            "B dialled A on the join protocol, and that is over",
        );
        assert_eq!(
            link(&mut client_b, a.id()).await,
            None,
            "and A dialled nobody",
        );

        client_a
            .ping(b.id())
            .await
            .expect("A dials B on the member protocol");

        assert_eq!(
            link(&mut client_a, b.id()).await,
            Some(Route::Direct),
            "A dialled B and B answered: these nodes run in LocalOnly, which has no relay",
        );
        assert_eq!(
            link(&mut client_b, a.id()).await,
            Some(Route::Direct),
            "B holds the connection it answered A on",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pair_with_the_default_idle_window_holds_a_connection_past_idle() {
    bounded(async {
        let (a, b) = joined_pair_with(DEFAULT_IDLE_LIMIT).await;
        let mut client_a = a.client().await;
        let mut client_b = b.client().await;

        client_a.ping(b.id()).await.expect("A pings B");
        tokio::time::sleep(IDLE * 4).await;

        assert_eq!(
            link(&mut client_a, b.id()).await,
            Some(Route::Direct),
            "A still holds the connection it dialled",
        );
        assert_eq!(
            link(&mut client_b, a.id()).await,
            Some(Route::Direct),
            "and B the one it answered",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_nobody_has_dialled_reports_no_link() {
    bounded(async {
        let (a, b, c, _client_a, mut client_b, mut client_c) = joined_trio().await;

        for (client, other, who) in [
            (&mut client_c, b.id(), "C has never dialled B"),
            (
                &mut client_b,
                c.id(),
                "B was told about C and never dialled it",
            ),
        ] {
            assert_eq!(
                link(client, other).await,
                None,
                "{who}, so there is nothing to report a route for",
            );
        }

        client_c
            .ping(a.id())
            .await
            .expect("C pings the node that invited it");

        assert_eq!(
            link(&mut client_c, a.id()).await,
            Some(Route::Direct),
            "the member C dialled",
        );
        assert_eq!(
            link(&mut client_c, b.id()).await,
            None,
            "B is still a member nobody has dialled",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_nobody_uses_is_closed_after_its_idle_window() {
    bounded(async {
        let (a, b) = joined_pair().await;
        let mut client_a = a.client().await;
        let mut client_b = b.client().await;

        client_a.ping(b.id()).await.expect("A pings B");

        assert_eq!(
            link(&mut client_a, b.id()).await,
            Some(Route::Direct),
            "held straight after the ping that made it",
        );
        assert_eq!(
            link(&mut client_b, a.id()).await,
            Some(Route::Direct),
            "and B holds it too",
        );

        tokio::time::sleep(IDLE * 4).await;

        assert_eq!(
            link(&mut client_a, b.id()).await,
            None,
            "A's connection to B went unused for {IDLE:?} and is gone",
        );
        assert_eq!(
            link(&mut client_b, a.id()).await,
            None,
            "A hung up on B, so B's entry for A went with it",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_someone_keeps_using_outlives_its_idle_window() {
    bounded(async {
        let member = CountingMember::default();
        let s = Peer::bind_member(member.clone()).await;

        let (mut config, _network, dir) = seeded_config(&[s.addr()]);
        config.idle_limit = IDLE;
        let a = TestNode::spawn_in(config, dir).await;
        let mut client_a = a.client().await;
        until_held(&mut client_a, s.id()).await;

        let until = std::time::Instant::now() + IDLE * 6;
        let mut pings = 0;

        while std::time::Instant::now() < until {
            client_a
                .ping(s.id())
                .await
                .expect("A pings S again, inside the window the last ping moved on");
            pings += 1;

            tokio::time::sleep(IDLE / 4).await;
        }

        assert!(
            pings > 2,
            "the point of this test is more than one ping: {pings}"
        );
        assert_eq!(
            member.count(),
            1,
            "S was dialled once, however many pings travelled on that connection",
        );
        assert_eq!(
            link(&mut client_a, s.id()).await,
            Some(Route::Direct),
            "pings for longer than {IDLE:?} kept the connection, and what it reports, alive",
        );

        s.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reporting_a_network_dials_nobody() {
    bounded(async {
        let member = CountingMember::default();
        let s = Peer::bind_member(member.clone()).await;

        let (config, _network, dir) = seeded_config(&[s.addr()]);
        let a = TestNode::spawn_in(config, dir).await;
        let mut client_a = a.client().await;
        until_held(&mut client_a, s.id()).await;
        assert_eq!(member.count(), 1, "the dial A starts with");

        for _ in 0..3 {
            let network = client_a.network().await.expect("network on A");
            assert!(network.is_member(s.id()), "S is in A's record");
        }

        assert_eq!(
            member.count(),
            1,
            "answering `noos net` dialled nobody to find out",
        );

        s.close().await;
    })
    .await;
}

#[test]
fn a_connection_outlives_the_request_that_made_it() {
    assert!(
        DEFAULT_IDLE_LIMIT > DEFAULT_PING_LIMIT,
        "an idle connection is worth holding longer than one ping may take: {DEFAULT_IDLE_LIMIT:?} \
         vs {DEFAULT_PING_LIMIT:?}",
    );
    assert!(
        DEFAULT_IDLE_LIMIT > DEFAULT_ANNOUNCE_TIMEOUT,
        "and longer than one announcement is waited for, which is what dialled it: \
         {DEFAULT_IDLE_LIMIT:?} vs {DEFAULT_ANNOUNCE_TIMEOUT:?}",
    );
}
