//! The key exchange connections between nodes agree their keys with: X25519MLKEM768, the
//! post-quantum one, between two nodes on this version, and X25519 with a node on noos 0.1.14 or
//! earlier, which offers nothing else.
//!
//! A node on 0.1.14 is a node here with [`Config::post_quantum`] turned off: that is the only
//! thing that differs on the wire between that release and this one. Which key exchange a
//! connection used is what [`Pong::post_quantum`] says for the connection a ping travelled on.
//!
//! [`Config::post_quantum`]: noos_node::Config::post_quantum
//! [`Pong::post_quantum`]: noos_node::Pong::post_quantum

use iroh::SecretKey;
use noos_node::{Client, Config, Error, NodeId, SocketName};

use crate::common::{TestNode, bounded, issue, spawn_changing_config, temp_config};

/// A node standing in for one on noos 0.1.14, which agrees its keys with X25519 alone.
async fn on_0_1_14() -> TestNode {
    spawn_changing_config(|config: &mut Config| config.post_quantum = false).await
}

/// `joiner` joins `inviter`'s network with a code `inviter` issued, and returns a client for each.
async fn join(inviter: &TestNode, joiner: &TestNode) -> (Client, Client) {
    let invite = issue(inviter).await;
    let mut client_joiner = joiner.client().await;
    client_joiner
        .join(&invite)
        .await
        .expect("the joiner joins with the inviter's code");

    (inviter.client().await, client_joiner)
}

#[tokio::test(flavor = "multi_thread")]
async fn two_nodes_on_this_version_agree_keys_with_x25519mlkem768() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        let (mut client_a, mut client_b) = join(&a, &b).await;

        let pong = client_a.ping(b.id()).await.expect("A pings B");
        assert!(pong.post_quantum, "A's connection to B: {pong:?}");

        let pong = client_b.ping(a.id()).await.expect("B pings A");
        assert!(pong.post_quantum, "B's connection to A: {pong:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_on_0_1_14_agrees_keys_with_x25519_whichever_end_dials() {
    bounded(async {
        let new = TestNode::spawn().await;
        let old = on_0_1_14().await;
        let (mut client_new, mut client_old) = join(&new, &old).await;

        let pong = client_new.ping(old.id()).await.expect("the new node pings");
        assert!(!pong.post_quantum, "the new node's connection: {pong:?}");

        let pong = client_old.ping(new.id()).await.expect("the old node pings");
        assert!(!pong.post_quantum, "the old node's connection: {pong:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_on_this_version_joins_with_a_code_from_a_node_on_0_1_14() {
    bounded(async {
        let old = on_0_1_14().await;
        let new = TestNode::spawn().await;
        let (mut client_old, mut client_new) = join(&old, &new).await;

        let network = client_new.network().await.expect("the new node's network");
        assert!(network.is_member(old.id()), "{network:?}");
        let network = client_old.network().await.expect("the old node's network");
        assert!(network.is_member(new.id()), "{network:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_on_0_1_14_joins_with_a_code_from_a_node_on_this_version() {
    bounded(async {
        let new = TestNode::spawn().await;
        let old = on_0_1_14().await;
        let (mut client_new, mut client_old) = join(&new, &old).await;

        let network = client_old.network().await.expect("the old node's network");
        assert!(network.is_member(new.id()), "{network:?}");
        let network = client_new.network().await.expect("the new node's network");
        assert!(network.is_member(old.id()), "{network:?}");
    })
    .await;
}

/// The key a node on 0.1.14 wrote, its 32-byte ed25519 seed, gives the same node ID here.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_keeps_the_node_id_its_key_from_0_1_14_gives() {
    bounded(async {
        let (config, dir) = temp_config();
        std::fs::create_dir_all(&config.data_dir).expect("create the data directory");
        let seed = [0x2a; 32];
        std::fs::write(config.secret_key_path(), seed).expect("write the key as 0.1.14 did");
        let expected = NodeId::from(SecretKey::from_bytes(&seed).public());

        let node = TestNode::spawn_in(config, dir).await;

        assert_eq!(node.id(), expected);
        assert_eq!(node.client().await.node_id(), expected);
    })
    .await;
}

/// A node that restarts and forwards straight away to a member on 0.1.12, which offers X25519
/// alone and has no forward protocol, hears at once that the member doesn't expose the name,
/// whether or not it has dialled that member again yet.
///
/// A refusal it doesn't hear, the new node waits out its member wait,
/// [`MEMBER_WAIT`], for. "At once" is within half of that, [`AT_ONCE`]: far more than the
/// moment a refusal takes, so a slow machine doesn't fail it, and far less than the wait.
#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_node_hears_at_once_that_a_member_on_0_1_12_does_not_expose() {
    /// How long the new node waits for a member, its ping limit: twice the default, so that
    /// [`AT_ONCE`] is well within it.
    const MEMBER_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
    /// How soon the new node hears the refusal.
    const AT_ONCE: std::time::Duration = std::time::Duration::from_secs(10);

    bounded(async {
        let old = spawn_changing_config(|config: &mut Config| {
            config.withhold(noos_node::Shared::Sockets);
        })
        .await;
        let new =
            spawn_changing_config(|config: &mut Config| config.ping_limit = MEMBER_WAIT).await;
        join(&old, &new).await;
        let new = new.restart().await;

        let asked_at = std::time::Instant::now();
        let name: SocketName = "web".parse().expect("a name");
        let refused = new.client().await.forward(old.id(), &name).await;

        match refused {
            Err(Error::DoesNotExpose { node, .. }) => assert_eq!(node, old.id()),
            other => panic!("expected DoesNotExpose, got {:?}", other.err()),
        }
        assert!(asked_at.elapsed() < AT_ONCE, "{:?}", asked_at.elapsed());
    })
    .await;
}
