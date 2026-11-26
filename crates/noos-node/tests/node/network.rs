//! Networks: who is a member of what, how members learn about each other, and what
//! leaving does.
//!
//! Membership belongs to the network, not to the pair of nodes that met: a node that
//! was invited by A must list the members A invited too, and it must reach them
//! without ever having held one of their invites.

use std::time::Duration;

use noos_node::{Error, Network, Route};

use crate::common::{TestNode, joined_trio};

#[tokio::test(flavor = "multi_thread")]
async fn invite_and_join_makes_one_network_with_both_members() {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;

    // A invites; B joins with the ticket.
    let mut client_a = a.client().await;
    let invite = client_a.invite().await.expect("A issues an invite");

    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins A's network");

    // Neither node was in a network before, so this one formed with both in it, and
    // both store the same network ID.
    let net_a = client_a.net().await.expect("net on A");
    let net_b = client_b.net().await.expect("net on B");

    let network = net_a.network.expect("A's invite formed a network");
    assert_eq!(net_b.network, Some(network), "B joined that same network");

    assert!(net_a.is_member(b.id()), "A should trust B");
    assert!(net_b.is_member(a.id()), "B should trust A");

    // A node is not a member of its own network.
    assert!(!net_a.is_member(a.id()), "A must not list itself");
    assert_eq!(net_a.members.len(), 1, "A lists only B: {net_a:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_member_lists_every_other_member() {
    // A invited B, then A invited C. B and C never met each other.
    let (_a, b, c, mut client_a, mut client_b, mut client_c) = joined_trio().await;

    let net_a = client_a.net().await.expect("net on A");
    let net_b = client_b.net().await.expect("net on B");
    let net_c = client_c.net().await.expect("net on C");

    // One network, not three pairwise agreements.
    let network = net_a.network.expect("A formed a network");
    assert_eq!(net_b.network, Some(network), "B: {net_b:?}");
    assert_eq!(net_c.network, Some(network), "C: {net_c:?}");

    // C lists B, though C never held an invite from B, and the other way round.
    assert!(net_b.is_member(c.id()), "B should list C: {net_b:?}");
    assert!(net_c.is_member(b.id()), "C should list B: {net_c:?}");
    assert_eq!(net_a.members.len(), 2, "A: {net_a:?}");
    assert_eq!(net_b.members.len(), 2, "B: {net_b:?}");
    assert_eq!(net_c.members.len(), 2, "C: {net_c:?}");

    // So C can reach B directly: A is not a middleman for its own members.
    let pong = client_c
        .ping(b.id())
        .await
        .expect("C pings B without going through A");
    assert!(pong.rtt > Duration::ZERO, "{pong:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn any_member_can_invite() {
    // B did not form this network, and it may invite anyway.
    let (a, _b, _c, mut client_a, mut client_b, _client_c) = joined_trio().await;

    let invite = client_b.invite().await.expect("B issues an invite");
    let d = TestNode::spawn().await;
    let mut client_d = d.client().await;
    client_d.join(&invite).await.expect("D joins on B's invite");

    let net_a = client_a.net().await.expect("net on A");
    let net_d = client_d.net().await.expect("net on D");

    // D joined the network it was invited to, not a new one of its own.
    assert_eq!(net_d.network, net_a.network, "D joined B's network");

    // A never met D: it learned about it from B's announcement.
    assert!(net_a.is_member(d.id()), "A should list D: {net_a:?}");
    assert_eq!(net_a.members.len(), 3, "A lists B, C and D: {net_a:?}");

    // And D learned the whole network from B, not only B.
    assert!(net_d.is_member(a.id()), "D should list A too: {net_d:?}");
    assert_eq!(net_d.members.len(), 3, "D lists A, B and C: {net_d:?}");

    // D can reach the members it was only told about.
    client_d
        .ping(a.id())
        .await
        .expect("D pings A, a member it never met");
}

#[tokio::test(flavor = "multi_thread")]
async fn join_while_in_a_network_is_refused_locally() {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;
    let c = TestNode::spawn().await;

    let mut client_a = a.client().await;
    let invite = client_a.invite().await.expect("A issues an invite");
    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins A");

    let network = client_b
        .net()
        .await
        .expect("net on B")
        .network
        .expect("B is in a network");

    // C is in no network, so its invite is a real offer to form one; B simply cannot
    // take it while it is already in one.
    let mut client_c = c.client().await;
    let c_invite = client_c.invite().await.expect("C issues an invite");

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
    let net_c = client_c.net().await.expect("net on C");
    assert_eq!(net_c.network, None, "C is still in no network: {net_c:?}");
    assert!(net_c.members.is_empty(), "C has no members: {net_c:?}");

    // And B is still exactly where it was.
    let net_b = client_b.net().await.expect("net on B");
    assert_eq!(net_b.network, Some(network));
    assert!(net_b.is_member(a.id()), "B still lists A: {net_b:?}");
    assert_eq!(net_b.members.len(), 1, "B lists only A: {net_b:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn invite_is_single_use() {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;

    let mut client_a = a.client().await;
    let invite = client_a.invite().await.expect("A issues an invite");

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
    let net_c = client_c.net().await.expect("net on C");
    assert_eq!(net_c.network, None, "C joined nothing: {net_c:?}");
    assert!(net_c.members.is_empty(), "C has no members: {net_c:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offline_member_stays_a_member() {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;

    let mut client_a = a.client().await;
    let invite = client_a.invite().await.expect("A issues an invite");
    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins A");

    let b_id = b.id();
    let b_offline = b.stop().await;

    // Nothing answers B, yet B is still a member: membership is stored, not observed.
    let net_a = client_a.net().await.expect("net on A");
    assert!(net_a.is_member(b_id), "B is offline but still trusted");
    let member = net_a.member(b_id).expect("A keeps a record for B");
    assert_eq!(
        member.connection, None,
        "no link can be open to a node that is not running: {member:?}"
    );

    // And it is still a member when B comes back.
    let b = b_offline.start().await;
    let net_a = client_a.net().await.expect("net on A");
    assert!(net_a.is_member(b.id()), "A should still list B: {net_a:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ping_shows_the_link_as_direct() {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;

    let mut client_a = a.client().await;
    let invite = client_a.invite().await.expect("A issues an invite");
    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins A");

    client_a.ping(b.id()).await.expect("A dials B to ping it");

    let net_a = client_a.net().await.expect("net on A");
    let member = net_a.member(b.id()).expect("B is a member");
    // These nodes run with NetworkMode::LocalOnly, which has no relays at all, so a
    // link that exists is a direct one.
    assert_eq!(
        member.connection,
        Some(Route::Direct),
        "link to B: {member:?}",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offline_member_learns_a_join_it_missed() {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;

    let mut client_a = a.client().await;
    let invite = client_a.invite().await.expect("A issues an invite");
    let mut client_b = b.client().await;
    client_b.join(&invite).await.expect("B joins A");

    // B is offline while A invites C, so B cannot hear about it.
    let b_offline = b.stop().await;

    let c = TestNode::spawn().await;
    let invite = client_a.invite().await.expect("A invites C");
    let mut client_c = c.client().await;
    client_c.join(&invite).await.expect("C joins");

    // B comes back and dials A, which is where the two exchange what they know.
    let b = b_offline.start().await;
    let mut client_b = b.client().await;
    client_b
        .ping(a.id())
        .await
        .expect("B dials A, and they sync their member lists");

    let net_a = client_a.net().await.expect("net on A");
    let net_b = client_b.net().await.expect("net on B");
    assert_eq!(
        net_b.network, net_a.network,
        "B is in the same network as A"
    );
    assert!(
        net_b.is_member(c.id()),
        "B should have learned about C from A: {net_b:?}"
    );
    assert_eq!(net_b.members.len(), 2, "B lists A and C: {net_b:?}");

    // A member list has to carry addresses too: with no lookup service, B could
    // otherwise only ever reach the member it happened to sync from.
    let pong = client_b
        .ping(c.id())
        .await
        .expect("B can dial C on the addresses the sync carried");
    assert!(pong.rtt > Duration::ZERO, "{pong:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn leave_removes_the_node_everywhere() {
    let (_a, _b, c, mut client_a, mut client_b, mut client_c) = joined_trio().await;

    client_c.leave().await.expect("C leaves");

    // C forgets the network entirely: no ID, no members.
    let net_c = client_c.net().await.expect("net on C");
    assert_eq!(net_c.network, None, "C left: {net_c:?}");
    assert!(net_c.members.is_empty(), "C has no members left: {net_c:?}");

    // The members C could reach heard the announcement.
    let net_a = client_a.net().await.expect("net on A");
    assert!(
        !net_a.is_member(c.id()),
        "A should have dropped C: {net_a:?}"
    );
    assert_eq!(net_a.members.len(), 1, "A lists only B: {net_a:?}");

    let net_b = client_b.net().await.expect("net on B");
    assert!(
        !net_b.is_member(c.id()),
        "B should have dropped C: {net_b:?}"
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
}

#[tokio::test(flavor = "multi_thread")]
async fn leave_without_a_network_is_refused() {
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
    let net_a = client_a.net().await.expect("net on A");
    assert_eq!(net_a, Network::default(), "{net_a:?}");
    client_a
        .invite()
        .await
        .expect("A invites, forming a network");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_member_list_does_not_re_add_a_member_that_left() {
    let (a, b, c, mut client_a, _client_b, mut client_c) = joined_trio().await;

    // B is offline, so its copy of the member list is about to go out of date.
    let b_offline = b.stop().await;

    client_c.leave().await.expect("C leaves while B is offline");

    let net_a = client_a.net().await.expect("net on A");
    assert!(!net_a.is_member(c.id()), "A records the removal: {net_a:?}");

    // B still holds C as a member. A plain merge of the two lists would re-add it.
    let b = b_offline.start().await;
    let mut client_b = b.client().await;
    client_b.ping(a.id()).await.expect("B syncs with A");

    let net_a = client_a.net().await.expect("net on A");
    let net_b = client_b.net().await.expect("net on B");
    assert!(!net_a.is_member(c.id()), "A keeps C removed: {net_a:?}");
    assert!(
        !net_b.is_member(c.id()),
        "B's older list must not re-add C: {net_b:?}"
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
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_left_can_join_again() {
    let (_a, b, c, mut client_a, mut client_b, mut client_c) = joined_trio().await;

    client_c.leave().await.expect("C leaves");

    // Any member can invite the node that left, and this new join must beat the
    // removal marker the network still keeps.
    let invite = client_a.invite().await.expect("A invites C back");
    client_c.join(&invite).await.expect("C joins again");

    let net_c = client_c.net().await.expect("net on C");
    let network = net_c.network.expect("C is in a network again");
    assert_eq!(net_c.members.len(), 2, "C lists A and B: {net_c:?}");

    let net_a = client_a.net().await.expect("net on A");
    assert!(net_a.is_member(c.id()), "A lists C again: {net_a:?}");

    // B was reachable when C rejoined, and must take the new membership over its own
    // removal marker.
    let net_b = client_b.net().await.expect("net on B");
    assert!(net_b.is_member(c.id()), "B lists C again: {net_b:?}");
    assert_eq!(
        net_b.network,
        Some(network),
        "the same network, not a new one"
    );

    // Leaving did not change who C is, so C is still dialled by the ID the network
    // already had for it.
    assert!(net_b.member(c.id()).is_some(), "B has a record for C");
    client_c
        .ping(b.id())
        .await
        .expect("C can reach B again after rejoining");
}
