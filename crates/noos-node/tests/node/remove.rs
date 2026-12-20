use std::time::Duration;

use noos_node::{Config, Error, NodeId};

use crate::common::{
    TRIO_ANNOUNCE_LIMIT, TestNode, bounded, issue, joined_trio, spawn_changing_config, stranger,
    until_network,
};

const QUIET: Duration = Duration::from_secs(3);

fn free_port() -> u16 {
    std::net::UdpSocket::bind(("0.0.0.0", 0))
        .and_then(|socket| socket.local_addr())
        .expect("bind a UDP socket to find a free port")
        .port()
}

#[derive(Debug, Clone, Copy, Default)]
struct Kind {
    fixed_port: bool,
    old: bool,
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

async fn join(joiner: &TestNode, inviter: &TestNode) {
    let invite = issue(inviter).await;
    joiner
        .client()
        .await
        .join(&invite)
        .await
        .expect("join the inviter's network");
}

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

async fn remove(node: &TestNode, member: NodeId) {
    node.client()
        .await
        .remove(member)
        .await
        .expect("remove the member");
}

async fn until_lists(node: &TestNode, what: &str, listed: &[NodeId], unlisted: &[NodeId]) {
    let mut client = node.client().await;
    until_network(&mut client, what, |network| {
        listed.iter().all(|id| network.is_member(*id))
            && unlisted.iter().all(|id| !network.is_member(*id))
    })
    .await;
}

async fn remove_and_tell(node: &TestNode, member: NodeId, told: &[&TestNode]) {
    remove(node, member).await;
    for other in told {
        until_lists(other, "told of the removal", &[node.id()], &[member]).await;
    }
}

async fn expect_refused(from: &TestNode, to: &TestNode) {
    match from.client().await.ping(to.id()).await {
        Err(Error::Rejected { node, .. }) => assert_eq!(node, to.id()),
        other => panic!("{} should refuse {}, got {other:?}", to.id(), from.id()),
    }
}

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

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_survives_a_restart() {
    bounded(async {
        let mut nodes = network_of(&[FIXED, NEW, NEW]).await;
        let c = nodes.pop().expect("C");
        let b = nodes.pop().expect("B");
        let a = nodes.pop().expect("A");
        remove_and_tell(&a, b.id(), &[&c]).await;

        let a = a.stop().await.start_on_its_port().await;
        until_lists(&a, "A after a restart", &[c.id()], &[b.id()]).await;
        expect_refused(&b, &a).await;
    })
    .await;
}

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

#[tokio::test(flavor = "multi_thread")]
async fn every_member_learns_of_a_removal_within_10_seconds() {
    bounded(async {
        let (a, b, c) = (spawn(NEW).await, spawn(NEW).await, spawn(NEW).await);
        join(&b, &c).await;
        join(&a, &c).await;

        remove(&a, b.id()).await;

        until_lists(&c, "C learns that B was removed", &[a.id()], &[b.id()]).await;
        expect_refused(&b, &c).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_was_offline_learns_of_a_removal_when_it_starts() {
    bounded(async {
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

#[tokio::test(flavor = "multi_thread")]
async fn a_member_passes_on_a_removal_it_learned() {
    bounded(async {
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

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_node_cannot_join_again() {
    bounded(async {
        let (a, b, c, mut client_a, mut client_b, _client_c) = joined_trio().await;
        let before = issue(&a).await;

        client_a.remove(b.id()).await.expect("A removes B");
        until_lists(&c, "C learns of the removal", &[a.id()], &[b.id()]).await;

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

#[tokio::test(flavor = "multi_thread")]
async fn removals_made_at_once_hold_at_each_member_as_heard_first() {
    bounded(async {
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

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_beats_an_old_members_record() {
    bounded(async {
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

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_node_is_refused_on_a_connection_it_already_held() {
    bounded(async {
        let (a, b, _c, mut client_a, mut client_b, _client_c) = joined_trio().await;
        client_b.ping(a.id()).await.expect("B reaches A");

        client_a.remove(b.id()).await.expect("A removes B");

        expect_refused(&b, &a).await;
        assert!(client_b.network().await.expect("B").is_member(a.id()));
    })
    .await;
}
