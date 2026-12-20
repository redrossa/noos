use iroh::SecretKey;
use noos_node::{Client, Config, Error, NodeId, SocketName};

use crate::common::{TestNode, bounded, issue, spawn_changing_config, temp_config};

async fn on_0_1_14() -> TestNode {
    spawn_changing_config(|config: &mut Config| config.post_quantum = false).await
}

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

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_node_hears_at_once_that_a_member_on_0_1_12_does_not_expose() {
    const MEMBER_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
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
