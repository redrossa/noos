//! First start creates the node's state; a restart with the same data directory
//! must read it back, so a node keeps one identity.

use std::os::unix::fs::PermissionsExt;

use crate::common::TestNode;

#[tokio::test(flavor = "multi_thread")]
async fn spawn_creates_the_secret_key_on_first_start() {
    let node = TestNode::spawn().await;

    let key = node.config.secret_key_path();
    let mode = std::fs::metadata(&key)
        .expect("the node should have written its secret key")
        .permissions();
    assert_eq!(
        mode.mode() & 0o777,
        0o600,
        "the secret key must be readable only by its owner",
    );

    // The network file may not exist yet: the node has no members, but the data
    // directory does.
    assert!(
        node.config.data_dir.is_dir(),
        "the node should have created its data directory",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn node_id_is_the_same_after_a_restart() {
    let first = TestNode::spawn().await;
    let id = first.id();

    let again = first.restart().await;

    assert_eq!(again.id(), id, "a restart must reuse the stored key");
}

#[tokio::test(flavor = "multi_thread")]
async fn separate_data_dirs_are_separate_nodes() {
    let a = TestNode::spawn().await;
    let b = TestNode::spawn().await;

    assert_ne!(a.id(), b.id(), "each node creates its own key");
}
