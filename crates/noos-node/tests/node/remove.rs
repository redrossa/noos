//! Removing a member: what the node that removes it does, how the other members learn of it,
//! and what the removed node can still do.
//!
//! A removal travels from member to member: any member that knows of one gives it to every
//! member it reaches, and a member takes removals only from members it hasn't removed. So the
//! tests here stop and start members to decide who hears what first. A member that has to be
//! reached again by members that did not see it restart is started on a port of its own
//! ([`Config::bind_port`]), so it comes back on the address they hold for it.
//!
//! A node on noos 0.1.9 doesn't speak the protocol removals travel on. A node with
//! [`Shared::Removals`] withheld stands in for one.
//!
//! [`Config::bind_port`]: noos_node::Config::bind_port
//! [`Shared::Removals`]: noos_node::Shared::Removals

use std::time::Duration;

use noos_node::{Config, Error, NodeId};

use crate::common::{
    TRIO_ANNOUNCE_LIMIT, TestNode, bounded, issue, joined_trio, spawn_changing_config, stranger,
    until_network,
};

/// How long a test watches a member to see that something does *not* reach it: past the time
/// a removal takes to travel between two members that reach each other.
const QUIET: Duration = Duration::from_secs(3);

/// A port nothing is bound on right now, for a member that has to come back on the same address.
fn free_port() -> u16 {
    std::net::UdpSocket::bind(("0.0.0.0", 0))
        .and_then(|socket| socket.local_addr())
        .expect("bind a UDP socket to find a free port")
        .port()
}

/// How a member in these tests is started.
#[derive(Debug, Clone, Copy, Default)]
struct Kind {
    /// On a port of its own, so it can stop and start again where its members dial it.
    fixed_port: bool,
    /// Standing in for a node on noos 0.1.9: no removals protocol.
    old: bool,
    /// Waiting the default 5 seconds for a member it tells something, not
    /// [`TRIO_ANNOUNCE_LIMIT`]: for the member whose announcement of a join a test can't do
    /// without, so that a busy machine doesn't lose it.
    patient: bool,
}

const NEW: Kind = Kind {
    fixed_port: false,
    old: false,
    patient: false,
};
const FIXED: Kind = Kind {
    fixed_port: true,
    old: false,
    patient: false,
};
const OLD: Kind = Kind {
    fixed_port: false,
    old: true,
    patient: false,
};

/// A node of `kind` that waits [`TRIO_ANNOUNCE_LIMIT`] for a member it tells something, unless
/// it is patient.
async fn spawn(kind: Kind) -> TestNode {
    spawn_changing_config(|config: &mut Config| {
        if !kind.patient {
            config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
        }
        if kind.fixed_port {
            config.bind_port = Some(free_port());
        }
        if kind.old {
            config.withhold(noos_node::Shared::Removals);
        }
    })
    .await
}

/// `joiner` joins `inviter`'s network with a code `inviter` issued.
async fn join(joiner: &TestNode, inviter: &TestNode) {
    let invite = issue(inviter).await;
    joiner
        .client()
        .await
        .join(&invite)
        .await
        .expect("join the inviter's network");
}

/// One node per kind, the first inviting every other one, in order.
async fn network_of(kinds: &[Kind]) -> Vec<TestNode> {
    let mut nodes = Vec::new();
    for kind in kinds {
        nodes.push(spawn(*kind).await);
    }
    for joiner in &nodes[1..] {
        join(joiner, &nodes[0]).await;
    }
    nodes
}

/// `node` removes `member`.
async fn remove(node: &TestNode, member: NodeId) {
    node.client()
        .await
        .remove(member)
        .await
        .expect("remove the member");
}

/// Wait until `node` lists `listed` and does not list `unlisted`, and fail saying `what` if it
/// doesn't within 10 seconds.
async fn until_lists(node: &TestNode, what: &str, listed: &[NodeId], unlisted: &[NodeId]) {
    let mut client = node.client().await;
    until_network(&mut client, what, |network| {
        listed.iter().all(|id| network.is_member(*id))
            && unlisted.iter().all(|id| !network.is_member(*id))
    })
    .await;
}

/// `node` removes `member`, and waits until each of `told` lists it nowhere, within
/// [`SETTLE_TIMEOUT`](crate::common::SETTLE_TIMEOUT).
///
/// `node` tells the other members in the background, over a connection it dials to each. A test
/// that stops `node` straight after the removal can stop it in the middle of that, and a
/// connection whose handshake or exchange is cut short is one a busy member can't confirm closed
/// in time: `node`'s close then runs out of its wait, and iroh keeps `node`'s port until it gives
/// up on that connection, which can be longer than a restart tries the port for.
async fn remove_and_tell(node: &TestNode, member: NodeId, told: &[&TestNode]) {
    remove(node, member).await;
    for other in told {
        until_lists(other, "told of the removal", &[node.id()], &[member]).await;
    }
}

/// `from`'s ping of `to` is refused by `to`: `to` doesn't take `from` as a member.
async fn expect_refused(from: &TestNode, to: &TestNode) {
    match from.client().await.ping(to.id()).await {
        Err(Error::Rejected { node, .. }) => assert_eq!(node, to.id()),
        other => panic!("{} should refuse {}, got {other:?}", to.id(), from.id()),
    }
}

/// Right after a removal, the node that made it lists the removed node nowhere, neither in its
/// network nor in its resources, won't dial it, and refuses it as it refuses a stranger.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_is_not_listed_and_is_refused() {
    bounded(async {
        let (a, b, c, mut client_a, _client_b, _client_c) = joined_trio().await;

        client_a.remove(b.id()).await.expect("A removes B");

        let network = client_a.network().await.expect("A's network");
        assert!(!network.is_member(b.id()), "{network:?}");
        assert!(
            network.is_member(c.id()),
            "C is still a member: {network:?}"
        );
        assert!(network.network.is_some(), "A is still in its network");

        let resources = client_a.resources().await.expect("A's resources");
        let reported: Vec<NodeId> = resources.members.iter().map(|m| m.node).collect();
        assert_eq!(reported, [c.id()], "B's hardware is forgotten");

        match client_a.ping(b.id()).await {
            Err(Error::NotMember { node }) => assert_eq!(node, b.id()),
            other => panic!("A should not dial B any more, got {other:?}"),
        }
        expect_refused(&b, &a).await;
    })
    .await;
}

/// A removal is kept on disk: a node that restarts still lists the removed node nowhere and still
/// refuses it.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_survives_a_restart() {
    bounded(async {
        // On a port of its own, so B still reaches it after the restart, to be refused.
        let mut nodes = network_of(&[FIXED, NEW, NEW]).await;
        let c = nodes.pop().expect("C");
        let b = nodes.pop().expect("B");
        let a = nodes.pop().expect("A");
        // C has the removal before A stops, so A isn't stopped in the middle of telling it.
        remove_and_tell(&a, b.id(), &[&c]).await;

        let a = a.stop().await.start_on_its_port().await;
        until_lists(&a, "A after a restart", &[c.id()], &[b.id()]).await;
        expect_refused(&b, &a).await;
    })
    .await;
}

/// When [`remove_and_tell`] returns, the members it waited for already list the removed node
/// nowhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_waited_for_has_reached_the_members_told() {
    bounded(async {
        let mut nodes = network_of(&[FIXED, NEW, NEW]).await;
        let c = nodes.pop().expect("C");
        let b = nodes.pop().expect("B");
        let a = nodes.pop().expect("A");

        remove_and_tell(&a, b.id(), &[&c]).await;

        let network_c = c.client().await.network().await.expect("C's network");
        assert!(!network_c.is_member(b.id()), "{network_c:?}");
        assert!(network_c.is_member(a.id()), "{network_c:?}");
    })
    .await;
}

/// What `remove` refuses, changing nothing: a node in no network, this node itself, and a node it
/// doesn't list, a member it already removed included. This node's own ID in no network is the
/// first of those.
#[tokio::test(flavor = "multi_thread")]
async fn remove_refuses_no_network_itself_and_non_members() {
    bounded(async {
        let alone = TestNode::spawn().await;
        let mut client = alone.client().await;
        for node in [stranger(), alone.id()] {
            match client.remove(node).await {
                Err(Error::NotInNetwork) => {}
                other => panic!("expected NotInNetwork for {node}, got {other:?}"),
            }
        }
        assert_eq!(client.network().await.expect("network").network, None);

        let (a, b, c, mut client_a, _client_b, _client_c) = joined_trio().await;
        let before = client_a.network().await.expect("A's network");

        match client_a.remove(a.id()).await {
            Err(Error::RemoveSelf) => {}
            other => panic!("expected RemoveSelf, got {other:?}"),
        }
        match client_a.remove(stranger()).await {
            Err(Error::NotMember { node }) => assert_eq!(node, stranger()),
            other => panic!("expected NotMember, got {other:?}"),
        }
        assert_eq!(
            client_a.network().await.expect("A's network"),
            before,
            "nothing changed"
        );

        client_a.remove(b.id()).await.expect("A removes B");
        match client_a.remove(b.id()).await {
            Err(Error::NotMember { node }) => assert_eq!(node, b.id()),
            other => panic!("expected NotMember for a removed member, got {other:?}"),
        }
        assert!(client_a.network().await.expect("A").is_member(c.id()));
    })
    .await;
}

/// Every other member learns of a removal within 10 seconds while both run, and then refuses the
/// removed node too.
#[tokio::test(flavor = "multi_thread")]
async fn every_member_learns_of_a_removal_within_10_seconds() {
    bounded(async {
        // C invites both, so every node knows every other from a join, not from an announcement
        // that may come late: B knows C to ping it, and C knows B to learn it was removed.
        let (a, b, c) = (spawn(NEW).await, spawn(NEW).await, spawn(NEW).await);
        join(&b, &c).await;
        join(&a, &c).await;

        remove(&a, b.id()).await;

        until_lists(&c, "C learns that B was removed", &[a.id()], &[b.id()]).await;
        expect_refused(&b, &c).await;
    })
    .await;
}

/// A member that was not running during a removal learns of it the next time it reaches a member
/// that knows of it: here, as it starts.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_was_offline_learns_of_a_removal_when_it_starts() {
    bounded(async {
        // C invites both, so every node knows every other from a join, not from an announcement
        // that may come late. C comes back on its own port, so the address B holds for it still
        // reaches it: on a new port, B's ping could fail for finding nobody at the old one, not
        // for C refusing it.
        let (a, b, c) = (spawn(NEW).await, spawn(NEW).await, spawn(FIXED).await);
        join(&b, &c).await;
        join(&a, &c).await;
        let c_offline = c.stop().await;

        remove(&a, b.id()).await;

        let c = c_offline.start_on_its_port().await;
        until_lists(
            &c,
            "C learns of the removal as it starts",
            &[a.id()],
            &[b.id()],
        )
        .await;
        expect_refused(&b, &c).await;
    })
    .await;
}

/// A member that learned of a removal passes it on, including one another member made: D hears of
/// A's removal of B from C, with A not running.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_passes_on_a_removal_it_learned() {
    bounded(async {
        // Each pair that has to know each other does so from a join, not from an announcement
        // that may come late: D invites B and C, so B and D know each other, and C and D do; C
        // invites A, so A knows B, and A and C know each other. D comes back on its own port, so
        // the address B holds for it still reaches it.
        let (a, b, c, d) = (
            spawn(NEW).await,
            spawn(NEW).await,
            spawn(NEW).await,
            spawn(FIXED).await,
        );
        join(&b, &d).await;
        join(&c, &d).await;
        join(&a, &c).await;
        let d_offline = d.stop().await;

        remove(&a, b.id()).await;
        until_lists(&c, "C learns from A", &[a.id()], &[b.id()]).await;
        let _a_offline = a.stop().await;

        let d = d_offline.start_on_its_port().await;
        until_lists(&d, "D learns from C", &[c.id()], &[b.id()]).await;
        expect_refused(&b, &d).await;
    })
    .await;
}

/// A removed node never joins that network again: after leaving, its join with an invite from a
/// member that knows of the removal is refused as removed, and leaves it in no network.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_node_cannot_join_again() {
    bounded(async {
        let (a, b, c, mut client_a, mut client_b, _client_c) = joined_trio().await;
        let before = issue(&a).await;

        client_a.remove(b.id()).await.expect("A removes B");
        until_lists(&c, "C learns of the removal", &[a.id()], &[b.id()]).await;

        // B isn't told, so it still counts itself in the network.
        let network_b = client_b.network().await.expect("B's network");
        assert!(network_b.is_member(a.id()), "{network_b:?}");
        client_b.leave().await.expect("B leaves, as on main");

        let after = issue(&c).await;
        for (inviter, invite) in [(&a, before), (&c, after)] {
            match client_b.join(&invite).await {
                Err(Error::Removed { node }) => assert_eq!(node, inviter.id()),
                other => panic!("expected Removed from {}, got {other:?}", inviter.id()),
            }
            let network_b = client_b.network().await.expect("B's network");
            assert_eq!(network_b.network, None, "the join changed nothing");
        }

        let network_a = client_a.network().await.expect("A's network");
        assert!(!network_a.is_member(b.id()), "{network_a:?}");
    })
    .await;
}

/// A member that let a removed node join before it heard of the removal removes it again once it
/// hears. M is offline while A removes B, and A is offline while M lets B back in; when A comes
/// back, M hears.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_let_a_removed_node_join_removes_it_once_it_hears() {
    bounded(async {
        let mut nodes = network_of(&[FIXED, NEW, FIXED]).await;
        let m = nodes.pop().expect("M");
        let b = nodes.pop().expect("B");
        let a = nodes.pop().expect("A");

        let m_offline = m.stop().await;
        remove(&a, b.id()).await;
        let a_offline = a.stop().await;
        let m = m_offline.start_on_its_port().await;

        let mut client_b = b.client().await;
        client_b.leave().await.expect("B leaves");
        join(&b, &m).await;
        until_lists(&m, "M lets B join", &[b.id()], &[]).await;

        let a = a_offline.start_on_its_port().await;
        until_lists(&m, "M hears of the removal", &[a.id()], &[b.id()]).await;
        expect_refused(&b, &m).await;
    })
    .await;
}

/// A removes B while B removes A, and C reaches both. C hears of A's removal first, so it refuses B
/// and never hears of B's: it lists A but not B. D, offline until then, hears of B's first, from B:
/// it lists B but not A. Once C and D reach each other, they pass their removals on to each other,
/// and both list neither A nor B.
#[tokio::test(flavor = "multi_thread")]
async fn removals_made_at_once_hold_at_each_member_as_heard_first() {
    bounded(async {
        // The members that pass removals to each other have to list each other: A and B, A and
        // C, B and D, and C and D. Joins link a node and its inviter both ways, and only three
        // joins link four nodes, so one link comes from an announcement: A invites B and C, D
        // joins through C, and C tells B of D. B takes that from C once A has told it of C. A
        // and C wait long enough for B to take what they tell it.
        let a = spawn(Kind {
            patient: true,
            ..NEW
        })
        .await;
        let b = spawn(NEW).await;
        let c = spawn(Kind {
            patient: true,
            ..FIXED
        })
        .await;
        let d = spawn(FIXED).await;
        join(&b, &a).await;
        join(&c, &a).await;
        join(&d, &c).await;
        until_lists(&b, "B hears of D from C", &[c.id(), d.id()], &[]).await;

        let d_offline = d.stop().await;
        remove(&a, b.id()).await;
        until_lists(&c, "C hears of A's removal first", &[a.id()], &[b.id()]).await;

        remove(&b, a.id()).await;
        tokio::time::sleep(QUIET).await;
        until_lists(&c, "C never hears of B's removal", &[a.id()], &[b.id()]).await;

        let (a_id, c_id) = (a.id(), c.id());
        let _a_offline = a.stop().await;
        let c_offline = c.stop().await;
        let d = d_offline.start_on_its_port().await;
        until_lists(&d, "D hears of B's removal first", &[b.id(), c_id], &[a_id]).await;

        let c = c_offline.start_on_its_port().await;
        until_lists(
            &c,
            "C hears of B's removal from D",
            &[d.id()],
            &[a_id, b.id()],
        )
        .await;
        until_lists(
            &d,
            "D hears of A's removal from C",
            &[c.id()],
            &[a_id, b.id()],
        )
        .await;
    })
    .await;
}

/// A member on noos 0.1.9 doesn't learn of removals: it keeps the removed node as a member, while
/// the other members, which learn, drop it.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_on_0_1_9_keeps_a_removed_node() {
    bounded(async {
        let mut nodes = network_of(&[NEW, NEW, OLD, NEW]).await;
        let d = nodes.pop().expect("D");
        let old = nodes.pop().expect("the old member");
        let b = nodes.pop().expect("B");
        let a = nodes.pop().expect("A");

        remove(&a, b.id()).await;
        until_lists(&d, "D learns of the removal", &[a.id()], &[b.id()]).await;
        tokio::time::sleep(QUIET).await;

        let network = old.client().await.network().await.expect("its network");
        assert!(network.is_member(b.id()), "{network:?}");
        assert!(network.is_member(a.id()), "{network:?}");
    })
    .await;
}

/// A removal beats an old member's record that still lists the removed node: a node that joins
/// through the old member is handed B as a member and still drops it, and the node that removed B
/// doesn't take it back when it syncs with the old member.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_beats_an_old_members_record() {
    bounded(async {
        // E learns of the removal only from A, so A has to list E, which only the old member's
        // announcement of E's join tells it: the old member waits long enough for A to take it.
        let a = spawn(NEW).await;
        let b = spawn(NEW).await;
        let old = spawn(Kind {
            patient: true,
            ..OLD
        })
        .await;
        join(&b, &a).await;
        join(&old, &a).await;

        remove(&a, b.id()).await;

        let e = spawn(NEW).await;
        join(&e, &old).await;
        until_lists(&a, "A hears of E from the old member", &[e.id()], &[]).await;
        until_lists(
            &e,
            "E learns of the removal, though the old member handed it B",
            &[a.id(), old.id()],
            &[b.id()],
        )
        .await;

        let a = a.restart().await;
        let mut client_a = a.client().await;
        client_a
            .ping(old.id())
            .await
            .expect("A syncs with the old member");
        until_lists(
            &a,
            "A after syncing with the old member",
            &[old.id(), e.id()],
            &[b.id()],
        )
        .await;
    })
    .await;
}

/// A connection the removed node holds to a member from before the removal doesn't carry its pings
/// past it: the member hangs up on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_node_is_refused_on_a_connection_it_already_held() {
    bounded(async {
        let (a, b, _c, mut client_a, mut client_b, _client_c) = joined_trio().await;
        client_b.ping(a.id()).await.expect("B reaches A");

        client_a.remove(b.id()).await.expect("A removes B");

        expect_refused(&b, &a).await;
        // B isn't told, so it still lists A.
        assert!(client_b.network().await.expect("B").is_member(a.id()));
    })
    .await;
}
