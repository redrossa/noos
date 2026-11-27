//! Joining: what a code does when a node presents it, and what each side keeps.
//!
//! A join is one exchange on `noos/join/1`: the joiner presents the invite's secret and
//! its own address, the inviter decides on the secret alone, and then each node writes a
//! record of the network. The tests here are about the decision and the record — the
//! membership consequences of both are in [`network`].
//!
//! A node answers a join without knowing who is asking: a joiner is not a member yet, so
//! nothing but the code can be checked. That is also why a wrong code must not disturb
//! the one the node actually issued.
//!
//! A join that reaches nothing has to end too, and these tests say how: an address that
//! never answers a dial is an unreachable node, an inviter that answers nothing is a
//! timeout, and both end within the joining node's own join limit rather than when a
//! command gives up on them.
//!
//! [`network`]: crate::network

use std::time::{Duration, Instant};

use iroh::{
    Endpoint,
    endpoint::{Connection, PortmapperConfig, presets},
    protocol::{AcceptError, ProtocolHandler, Router},
};
use noos_node::{Error, Invite, NetworkId, NodeId};

use crate::common::{
    SECRET, TestNode, bounded, invite_for, issue, spawn_changing_config, stranger,
};

/// A secret no node issued, for presenting an invite that was forged.
const FORGED_SECRET: [u8; 32] = [0x11; 32];

/// What every refused join says about its code, here as well as in the node.
///
/// A wrong secret, a spent code, a replaced one and an expired one all get these words:
/// an answer that said which would tell a stranger how close a guess came.
const BAD_CODE: &str = "invalid or expired code";

/// How long a node running in these tests may take over a join.
///
/// A join is bounded by the joining node's own [`Config::join_limit`], so a test that wants
/// a join to give up does not wait for the 30 seconds a real node allows: it starts the
/// joining node with a limit of its own, and checks that the limit is what ended the join.
///
/// [`Config::join_limit`]: noos_node::Config::join_limit
const JOIN_LIMIT: Duration = Duration::from_millis(300);

/// The ALPN a joiner dials, spelled out here for the same reason as in [`protocols`]: it is
/// the name another implementation dials.
///
/// [`protocols`]: crate::protocols
const JOIN_ALPN: &[u8] = b"noos/join/1";

/// A code whose lifetime has passed is refused, and refused in the same words as any
/// other refusal.
#[tokio::test(flavor = "multi_thread")]
async fn an_expired_code_is_refused() {
    bounded(async {
        let a =
            spawn_changing_config(|config| config.invite_ttl = Duration::from_millis(100)).await;
        let invite = issue(&a).await;

        tokio::time::sleep(Duration::from_millis(150)).await;

        let b = TestNode::spawn().await;
        let mut client_b = b.client().await;
        let err = client_b
            .join(&invite)
            .await
            .expect_err("a code past its lifetime must not enroll anyone");

        match err {
            Error::Rejected { node, reason } => {
                assert_eq!(node, a.id(), "the inviter is the one that refused");
                // The same words as a wrong or spent code: the joiner is not told which.
                assert_eq!(reason, BAD_CODE);
            }
            other => panic!("expected Rejected by A, got {other:?}"),
        }

        // Refusing changed nothing on either side.
        assert_node_in_no_network(&a).await;
        assert_node_in_no_network(&b).await;
    })
    .await
}

/// A code that a newer invite replaced is refused, in the same words.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_code_is_refused() {
    bounded(async {
        let a = TestNode::spawn().await;
        let old = issue(&a).await;
        let _current = issue(&a).await;

        let b = TestNode::spawn().await;
        let mut client_b = b.client().await;
        let err = client_b
            .join(&old)
            .await
            .expect_err("only the code in the slot enrolls anyone");

        match err {
            Error::Rejected { node, reason } => {
                assert_eq!(node, a.id());
                assert_eq!(reason, BAD_CODE);
            }
            other => panic!("expected Rejected by A, got {other:?}"),
        }

        assert_node_in_no_network(&a).await;
    })
    .await
}

/// A secret the node never issued is refused, and the code it did issue still works:
/// guessing wrong must not spend the real one.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_secret_is_refused_and_the_real_code_still_works() {
    bounded(async {
        let a = TestNode::spawn().await;
        let real = issue(&a).await;

        // The same node, the same address, a secret A never handed to anyone.
        let forged = Invite::new(a.addr(), FORGED_SECRET);

        let b = TestNode::spawn().await;
        let mut client_b = b.client().await;
        let err = client_b
            .join(&forged)
            .await
            .expect_err("a forged invite enrolls nobody");

        match err {
            Error::Rejected { node, reason } => {
                assert_eq!(node, a.id());
                assert_eq!(reason, BAD_CODE);
            }
            other => panic!("expected Rejected by A, got {other:?}"),
        }

        // C holds the invite A actually issued, and it still works.
        let c = TestNode::spawn().await;
        let mut client_c = c.client().await;
        client_c
            .join(&real)
            .await
            .expect("the code in the slot survives a wrong guess");

        let network_a = client_c.network().await.expect("network on C");
        assert!(network_a.is_member(a.id()), "C joined A's network");
    })
    .await
}

/// A node cannot join its own invite: that would make it a member of its own network.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_cannot_join_its_own_invite() {
    bounded(async {
        let a = TestNode::spawn().await;
        let invite = issue(&a).await;

        let mut client_a = a.client().await;
        let err = client_a
            .join(&invite)
            .await
            .expect_err("an invite is for another node to use");

        match err {
            Error::Rejected { node, reason } => {
                assert_eq!(
                    node,
                    a.id(),
                    "this node refused it, without dialling itself"
                );
                assert!(!reason.is_empty(), "and said why: {reason:?}");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }

        assert_node_in_no_network(&a).await;
    })
    .await
}

/// A joiner learns the members its inviter already had, though it never met them.
#[tokio::test(flavor = "multi_thread")]
async fn a_joiner_lists_the_members_its_inviter_had() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        let invite_b = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite_b).await.expect("B joins A");

        let invite_c = issue(&a).await;
        let c = TestNode::spawn().await;
        let mut client_c = c.client().await;
        client_c.join(&invite_c).await.expect("C joins A");

        let network_a = a.client().await.network().await.expect("A");
        let network_c = client_c.network().await.expect("C");

        assert_eq!(
            network_c.network, network_a.network,
            "C joined the network A had, not a new one"
        );

        // C never met B, and lists it anyway: the list travels with the join.
        assert!(
            network_c.is_member(b.id()),
            "C should list B: {network_c:?}"
        );
        assert!(network_c.is_member(a.id()), "and A: {network_c:?}");
        assert_eq!(network_c.members.len(), 2, "{network_c:?}");

        // A learned C directly, because A was the one that admitted it.
        assert!(
            network_a.is_member(c.id()),
            "A should list C: {network_a:?}"
        );
        assert_eq!(network_a.members.len(), 2, "{network_a:?}");
    })
    .await
}

/// Neither node lists itself: a member list holds the *other* members.
#[tokio::test(flavor = "multi_thread")]
async fn neither_node_lists_itself_after_a_join() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A");

        let network_a = a.client().await.network().await.expect("network on A");
        let network_b = client_b.network().await.expect("network on B");

        // Each side lists exactly the other node, and not itself.
        let on_a: Vec<NodeId> = network_a.members.iter().map(|m| m.node).collect();
        let on_b: Vec<NodeId> = network_b.members.iter().map(|m| m.node).collect();

        assert_eq!(
            on_a,
            vec![b.id()],
            "A lists B and nobody else: {network_a:?}"
        );
        assert_eq!(
            on_b,
            vec![a.id()],
            "B lists A and nobody else: {network_b:?}"
        );
    })
    .await
}

/// Both nodes still hold the network after they are stopped and started again: the join
/// is saved, not merely remembered.
#[tokio::test(flavor = "multi_thread")]
async fn both_nodes_keep_the_network_after_restarting() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A");

        let network = client_b
            .network()
            .await
            .expect("network on B")
            .network
            .expect("B joined a network");
        let a_id = a.id();
        let b_id = b.id();

        let a = a.stop().await.start().await;
        let b = b.stop().await.start().await;

        let mut client_a = a.client().await;
        let mut client_b = b.client().await;

        let network_a = client_a
            .network()
            .await
            .expect("network on A after the restart");
        let network_b = client_b
            .network()
            .await
            .expect("network on B after the restart");

        assert_eq!(network_a.network, Some(network), "{network_a:?}");
        assert_eq!(network_b.network, Some(network), "{network_b:?}");
        assert!(network_a.is_member(b_id), "A still lists B: {network_a:?}");
        assert!(network_b.is_member(a_id), "B still lists A: {network_b:?}");

        for node in [&a, &b] {
            assert!(
                node.config.network_path().exists(),
                "{} must hold the network",
                node.config.network_path().display(),
            );
        }
    })
    .await
}

/// A join whose answer never arrived can be done again, with a new code, and the network
/// does not gain a second copy of the node.
///
/// A node only records a join when the answer reaches it, so deleting this node's record
/// stands for an answer that was never delivered: the inviter still holds it as a member,
/// and it believes itself to be in no network.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_whose_join_was_lost_can_join_again() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        let invite = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite).await.expect("B joins A");

        let network: NetworkId = client_b
            .network()
            .await
            .expect("network on B")
            .network
            .expect("B is in a network");

        let b_stopped = b.stop().await;
        std::fs::remove_file(b_stopped.config.network_path())
            .expect("remove the record B never got an answer from");
        let b = b_stopped.start().await;

        let mut client_b = b.client().await;
        assert_node_in_no_network(&b).await;

        // A fresh code, because the first one was spent by the join that went half-done.
        let again = issue(&a).await;
        client_b
            .join(&again)
            .await
            .expect("B joins A again with a new code");

        let mut client_a = a.client().await;
        let network_a = client_a.network().await.expect("network on A");
        let network_b = client_b.network().await.expect("network on B");

        assert_eq!(
            network_a.network,
            Some(network),
            "A did not start a second network"
        );
        assert_eq!(
            network_b.network,
            Some(network),
            "B is in the network it was in"
        );

        assert_eq!(
            network_a.members.len(),
            1,
            "A lists B once, not twice: {network_a:?}"
        );
        assert_eq!(network_b.members.len(), 1, "B lists A once: {network_b:?}");
    })
    .await
}

/// A join is refused when the address the invite carries does not belong to the node the
/// invite names: iroh checks the node ID a dial was made to against whoever answers, so a
/// code cannot be presented to the wrong node.
#[tokio::test(flavor = "multi_thread")]
async fn an_invite_answered_by_the_wrong_node_is_refused() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        // A real address, on a node that is running, under a node ID that is not A's.
        let ip = *a
            .addr()
            .ip_addrs()
            .next()
            .expect("a local-only node advertises an address");
        let invite = invite_for(stranger(), ip, SECRET);

        let mut client_b = b.client().await;
        let err = client_b
            .join(&invite)
            .await
            .expect_err("whoever is behind that address is not the node the invite names");

        match err {
            Error::Unreachable { node, reason } => {
                assert_eq!(
                    node,
                    stranger(),
                    "the node the invite named is the one missing"
                );
                assert!(
                    !reason.is_empty(),
                    "and what the dial failed on: {reason:?}"
                );
            }
            other => panic!("expected Unreachable, got {other:?}"),
        }

        // Neither node joined anything: the handshake ended before an offer was sent.
        assert_node_in_no_network(&a).await;
        assert_node_in_no_network(&b).await;
    })
    .await
}

/// A join against an address nothing answers on ends as "unreachable", within the joining
/// node's own join limit.
///
/// The old behaviour was a timeout after the client's whole allowance: iroh keeps dialling
/// an address that does not answer, so "that node is not running" looked like "that node is
/// being slow", and the CLI could give up while its own node went on dialling. The node now
/// bounds the dial itself, which says which of the two it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_to_a_node_that_is_not_running_is_unreachable() {
    bounded(async {
        let a = TestNode::spawn().await;
        let invite = issue(&a).await;
        let inviter = a.id();
        // A node that stopped cleanly, on an address that was really its own.
        let _a_offline = a.stop().await;

        let c = spawn_changing_config(|config| config.join_limit = JOIN_LIMIT).await;
        let mut client_c = c.client().await;

        let started = Instant::now();
        let err = client_c
            .join(&invite)
            .await
            .expect_err("nothing is running on the address the invite carries");
        let took = started.elapsed();

        match err {
            Error::Unreachable { node, reason } => {
                assert_eq!(
                    node, inviter,
                    "the node the invite named is the one missing"
                );
                assert!(
                    !reason.is_empty(),
                    "and what the dial failed on: {reason:?}"
                );
            }
            other => panic!("expected Unreachable, got {other:?}"),
        }

        assert!(
            took < Duration::from_secs(2),
            "the join gave up after {took:?}, far past this node's join limit of \
             {JOIN_LIMIT:?}, which would be the client waiting on a node still dialling",
        );

        // Nothing was recorded: a join that never reached anyone made nobody a member.
        assert_node_in_no_network(&c).await;
    })
    .await
}

/// An inviter that takes the connection and then answers nothing is a timeout, not an
/// unreachable node: the difference is that a connection was actually opened.
///
/// The inviter here is a bare endpoint registered on `noos/join/1` that accepts a
/// connection and stays quiet, holding it open. Nothing is refused, so only a limit can end
/// the wait — and it is the joining node's limit, so its own command is answered long before
/// the client gives up on a join.
#[tokio::test(flavor = "multi_thread")]
async fn an_inviter_that_answers_nothing_is_a_timeout() {
    bounded(async {
        let silent = SilentInviter::bind().await;
        let invite = silent.invite();

        let c = spawn_changing_config(|config| config.join_limit = JOIN_LIMIT).await;
        let mut client_c = c.client().await;

        let started = Instant::now();
        let err = client_c
            .join(&invite)
            .await
            .expect_err("the inviter answers nothing at all");
        let took = started.elapsed();

        match err {
            Error::Timeout { after } => assert_eq!(
                after, JOIN_LIMIT,
                "the node reported the limit it gave up on, not the client's own",
            ),
            other => panic!("expected Timeout, got {other:?}"),
        }

        assert!(
            took < Duration::from_secs(2),
            "the join gave up after {took:?}, so the node answered its own command long \
             before the client's allowance for a join",
        );

        assert_node_in_no_network(&c).await;

        silent.close().await;
    })
    .await
}

/// A join limit is a ceiling, not a delay: a join that fits inside a short one still joins.
///
/// Without this, every test above could pass by giving up early.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_inside_its_limit_is_not_cut_short() {
    bounded(async {
        let a = TestNode::spawn().await;
        let c = spawn_changing_config(|config| config.join_limit = Duration::from_secs(2)).await;

        let invite = issue(&a).await;
        let mut client_c = c.client().await;
        client_c.join(&invite).await.expect("join inside the limit");

        let network_c = client_c.network().await.expect("network on C");
        let mut client_a = a.client().await;
        let network_a = client_a.network().await.expect("network on A");

        assert_eq!(
            network_c.network, network_a.network,
            "the same network on both: {network_c:?} / {network_a:?}",
        );
        assert!(network_c.network.is_some(), "and not two empty ones");
        assert!(network_c.is_member(a.id()), "C lists A: {network_c:?}");
    })
    .await
}

/// An endpoint that answers `noos/join/1` dials and then says nothing, holding the
/// connection open.
///
/// A stopped node cannot stand in for this: a dial that fails and a dial that succeeds and
/// then goes nowhere have to end differently.
#[derive(Debug)]
struct SilentInviter {
    endpoint: Endpoint,
    router: Router,
}

impl SilentInviter {
    /// Bind one on a free local port, with no relays and no address lookup, as a node in
    /// [`noos_node::NetworkMode::LocalOnly`](noos_node::NetworkMode::LocalOnly) has.
    async fn bind() -> SilentInviter {
        let endpoint = Endpoint::builder(presets::Minimal)
            .portmapper_config(PortmapperConfig::Disabled)
            .bind()
            .await
            .expect("bind a silent inviter");

        let router = Router::builder(endpoint.clone())
            .accept(JOIN_ALPN, SilentJoinHandler)
            .spawn();

        SilentInviter { endpoint, router }
    }

    /// An invite to it, carrying a secret it was never told about: it will not redeem one,
    /// it will not answer at all.
    fn invite(&self) -> Invite {
        Invite::new(self.endpoint.addr(), SECRET)
    }

    async fn close(self) {
        let _ = self.router.shutdown().await;
        self.endpoint.close().await;
    }
}

/// A join handler that accepts a connection and never answers.
#[derive(Debug, Clone)]
struct SilentJoinHandler;

impl ProtocolHandler for SilentJoinHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // Take the stream and say nothing on it, so the joiner has a connection to offer on
        // and nothing ever comes back.
        let _streams = connection.accept_bi().await?;
        let _ = connection.closed().await;
        Ok(())
    }
}

/// A node that reports no network also has no record on disk.
async fn assert_node_in_no_network(node: &TestNode) {
    let mut client = node.client().await;
    let network = client.network().await.expect("network");

    assert_eq!(network.network, None, "{network:?}");
    assert!(network.members.is_empty(), "{network:?}");
    assert!(
        !node.config.network_path().exists(),
        "{} must not have been created",
        node.config.network_path().display(),
    );
}
