//! The connections a node holds to its members, which is what a member's link reports.
//!
//! A route is only something a live connection can say, so a node has to keep the connection an
//! answer arrived over: a `noos net` that reported nothing connected straight after a ping that
//! just got an answer would be reporting a fact that had already stopped being true. Holding
//! every member connection open forever is the other failure, so a connection is held only while
//! something is using it — [`noos_node::Config::idle_limit`] says how long that is.
//!
//! The record holds connections, not beliefs. An entry appears when this node dials a member on
//! the member protocol or a member dials it, and disappears when that connection ends. A member
//! nobody has dialled is a member with no link, which is the ordinary state of a network whose
//! members have not met.
//!
//! [`noos_node::Config::idle_limit`]: noos_node::Config::idle_limit

use std::time::Duration;

use noos_node::{
    Client, DEFAULT_ANNOUNCE_TIMEOUT, DEFAULT_IDLE_LIMIT, DEFAULT_PING_LIMIT, NodeId, Route,
};

use crate::common::{
    TestNode, bounded, issue, joined_trio, seeded_config, spawn_changing_config, until_held,
};
use crate::protocols::{CountingMember, Peer};

/// How long a node in these tests holds a member connection nobody is using.
///
/// The default is 30 seconds, which is right for a person running two commands a second apart
/// and far too long for a test that wants to watch a connection go away.
const IDLE: Duration = Duration::from_millis(300);

/// A and B in one network — B joined on A's invite — with `IDLE` as their idle window.
///
/// Neither has dialled the other on the member protocol after the join: what a join leaves behind
/// is two member lists, not a connection.
async fn joined_pair() -> (TestNode, TestNode) {
    joined_pair_with(IDLE).await
}

/// A and B in one network, like [`joined_pair`], with `idle` as their idle window.
///
/// The window is also how long a node waits for a member that dialled it to say hello and sync,
/// which writes both records. With [`IDLE`], that and whatever a test asks next have to fit in
/// 300 ms, which a busy machine doesn't always give. A test that only needs a connection to be
/// there after the ping that made it, and doesn't watch it go away, gives them the default
/// window instead.
async fn joined_pair_with(idle: Duration) -> (TestNode, TestNode) {
    let a = spawn_changing_config(|config| config.idle_limit = idle).await;
    let b = spawn_changing_config(|config| config.idle_limit = idle).await;

    let invite = issue(&a).await;
    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins A's network");

    (a, b)
}

/// What this node's client reports as its link to `member`.
async fn link(client: &mut Client, member: NodeId) -> Option<Route> {
    let network = client.network().await.expect("network");

    network
        .member(member)
        .expect("the node keeps a record for its member")
        .connection
}

/// A ping leaves *both* nodes holding a connection to the other.
///
/// A dialled B, so A has a connection it dialled. B never dialled anybody, but the connection it
/// answered is one it holds too: what each side reports is what *it* has, and both have the same
/// connection.
#[tokio::test(flavor = "multi_thread")]
async fn a_ping_leaves_both_nodes_connected_to_each_other() {
    bounded(async {
        // The default window: this test watches a connection appear, not go away.
        let (a, b) = joined_pair_with(DEFAULT_IDLE_LIMIT).await;
        let mut client_a = a.client().await;
        let mut client_b = b.client().await;

        // First, what a join actually leaves behind: two member lists, and no connection.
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

/// A pair with the default idle window still holds a ping's connection after several of
/// [`IDLE`], so what a test asks straight after that ping doesn't race the window.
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

/// A member nobody has dialled is a member with no link, next to one that has just answered.
///
/// C knows about B from the member list its join carried, and B knows about C from the
/// announcement A sent: both are members of both, and neither has dialled the other. `noos net`
/// reports that difference rather than pretending a network is a set of open links.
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

        // A ping changes that for exactly the member it dialled, and for nobody else.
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

/// A connection nobody uses is closed, and both sides stop reporting it.
///
/// This is the other half of keeping a connection: held while it is useful, hung up once it is
/// not, so a node with a large network does not accumulate idle connections to members it has
/// stopped talking to. The hang-up is a normal close, so the member on the other end drops its
/// own entry at the same moment.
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

/// A connection that is being used is not closed by the idle window.
///
/// The window is since the *last* use, not since the connection was made: pings spread over longer
/// than the window keep one connection alive, rather than dialling a new one each time and handing
/// each of them to the idle window to close.
///
/// S is used here rather than a second node because what this test needs to know is how many dials
/// there were, and a member that counts its own connections is the only way to see that from
/// outside.
#[tokio::test(flavor = "multi_thread")]
async fn a_connection_someone_keeps_using_outlives_its_idle_window() {
    bounded(async {
        let member = CountingMember::default();
        let s = Peer::bind_member(member.clone()).await;

        let (mut config, _network, dir) = seeded_config(&[s.addr()]);
        config.idle_limit = IDLE;
        let a = TestNode::spawn_in(config, dir).await;
        let mut client_a = a.client().await;
        // A dials S as it starts: that is the one dial, and the pings reuse it.
        until_held(&mut client_a, s.id()).await;

        // Pings every quarter of the window, for six windows' worth of time.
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

/// Asking a node what its network looks like dials nobody.
///
/// `noos net` is a question to this node about its own record. S is a member in that record that
/// counts the connections dialled to it, so this also says what a reported link is *not*: not a
/// probe done on the way to answering. A dials S once as it starts, so the count is taken after
/// that.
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

/// The idle window is longer than the requests a connection is held for.
///
/// A link is reported to whoever asks next, and the next thing anybody does is a command, so a
/// window shorter than the request that produced the connection would leave a record that is
/// empty by the time anyone looks at it.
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
