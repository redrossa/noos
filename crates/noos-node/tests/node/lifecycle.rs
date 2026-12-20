//! First start creates the node's state; a restart with the same data directory must
//! read it back, so a node keeps one identity.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use noos_node::{Error, Node};

use crate::common::{TestNode, bounded};

/// The mode of a path, as `ls -l` would show its permission bits.
#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    std::fs::metadata(path)
        .unwrap_or_else(|err| panic!("{} should exist: {err}", path.display()))
        .permissions()
        .mode()
        & 0o777
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_creates_the_secret_key_on_first_start() {
    bounded(async {
        let node = TestNode::spawn().await;

        let key = node.config.secret_key_path();
        assert!(
            key.is_file(),
            "the node should have written its secret key to {}",
            key.display(),
        );
        // Windows has no modes: `windows.rs` in the CLI tests checks that another user
        // cannot open it.
        #[cfg(unix)]
        assert_eq!(
            mode(&key),
            0o600,
            "the secret key must be readable only by its owner",
        );

        // The node has no network, so it writes no network record: its absence is what
        // "in no network" means.
        assert!(
            !node.config.network_path().exists(),
            "a node with no network must not create {}",
            node.config.network_path().display(),
        );
        assert!(
            node.config.data_dir.is_dir(),
            "the node should have created its data directory",
        );
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn spawn_creates_the_data_dir_private_to_its_owner() {
    bounded(async {
        let node = TestNode::spawn().await;

        // The data directory holds the secret key, so nothing outside this account may
        // read it.
        assert_eq!(mode(&node.config.data_dir), 0o700, "{:?}", node.config);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_node_in_the_same_data_dir_is_refused() {
    bounded(async {
        let node = TestNode::spawn().await;

        let err = Node::spawn(node.config.clone())
            .await
            .expect_err("one data directory hosts one node");

        match err {
            Error::AlreadyRunning { data_dir } => assert_eq!(data_dir, node.config.data_dir),
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }

        // The node that holds the lock is unharmed: its key and its lock file are both
        // still there.
        assert!(node.config.secret_key_path().is_file(), "{:?}", node.config);
        assert!(node.config.lock_path().is_file(), "{:?}", node.config);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn node_id_is_the_same_after_a_restart() {
    bounded(async {
        let first = TestNode::spawn().await;
        let id = first.id();

        let again = first.restart().await;

        assert_eq!(again.id(), id, "a restart must reuse the stored key");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn separate_data_dirs_are_separate_nodes() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;

        assert_ne!(a.id(), b.id(), "each node creates its own key");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_releases_the_data_dir_for_the_next_node() {
    bounded(async {
        let stopped = TestNode::spawn().await.stop().await;

        // A shutdown released the lock, so this directory is free again: the failure to
        // expect here is AlreadyRunning.
        let again = Node::spawn(stopped.config.clone())
            .await
            .expect("the next node may take the directory");

        let id = again.id();
        again.shutdown().await.expect("shut node down");

        let third = Node::spawn(stopped.config.clone())
            .await
            .expect("and so on, one node at a time");
        assert_eq!(third.id(), id, "the same key every time");
        third.shutdown().await.expect("shut node down");
    })
    .await;
}
