use std::time::Duration;

use crate::common::{TestNode, bounded, issue, spawn_changing_config};

#[tokio::test(flavor = "multi_thread")]
async fn the_invite_names_this_node_and_carries_an_address() {
    bounded(async {
        let a = TestNode::spawn().await;
        let invite = issue(&a).await;

        assert_eq!(invite.node_id(), a.id(), "the invite names its node");

        assert!(
            invite.ip_addrs().next().is_some(),
            "the invite carries an address to dial: {invite:?}",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_invite_retires_the_code_before_it() {
    bounded(async {
        let a = TestNode::spawn().await;
        let first = issue(&a).await;
        let second = issue(&a).await;

        assert_ne!(
            first.secret(),
            second.secret(),
            "each invite gets its own secret",
        );
        assert_ne!(
            first.to_string(),
            second.to_string(),
            "so the two tickets differ too",
        );

        assert!(
            a.node.holds_invite(second.secret()),
            "the newest code is the one in the slot",
        );
        assert!(
            !a.node.holds_invite(first.secret()),
            "and the replaced one is not valid any more",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn inviting_alone_does_not_create_a_network() {
    bounded(async {
        let a = TestNode::spawn().await;
        let invite = issue(&a).await;

        assert!(
            !a.config.network_path().exists(),
            "{} should not exist after only inviting",
            a.config.network_path().display(),
        );

        assert_eq!(invite.node_id(), a.id());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_stops_working_once_its_ttl_has_passed() {
    bounded(async {
        let a =
            spawn_changing_config(|config| config.invite_ttl = Duration::from_millis(100)).await;
        let invite = issue(&a).await;

        assert!(
            a.node.holds_invite(invite.secret()),
            "the code the node just issued works",
        );

        tokio::time::sleep(Duration::from_millis(150)).await;

        assert!(
            !a.node.holds_invite(invite.secret()),
            "the node should have stopped accepting it once its lifetime passed",
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_empties_the_slot() {
    bounded(async {
        let a = TestNode::spawn().await;
        let invite = issue(&a).await;
        let id = a.id();

        assert!(a.node.holds_invite(invite.secret()), "the code is held");

        let again = a.restart().await;

        assert_eq!(again.id(), id, "the same node answers again");
        assert!(
            !again.node.holds_invite(invite.secret()),
            "and it holds no invite from before the restart",
        );
    })
    .await;
}
