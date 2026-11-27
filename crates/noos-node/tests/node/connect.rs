//! The CLI side needs a running node: `Client::connect` reports its absence instead of
//! hanging or inventing one, and it is the `Hello` exchange that says a node is really
//! there.

use std::time::Duration;

use noos_node::{Client, Error, Node};

use crate::common::{TestNode, temp_config};

/// Make the data directory exist without running a node in it, so a test can put
/// something odd in it first.
fn make_data_dir(config: &noos_node::Config) {
    std::fs::create_dir_all(&config.data_dir)
        .unwrap_or_else(|err| panic!("create {}: {err}", config.data_dir.display()));
}

#[tokio::test]
async fn connect_without_a_node_reports_node_not_running() {
    let (config, _dir) = temp_config();

    let err = Client::connect(&config)
        .await
        .expect_err("nothing is listening in this data dir");

    match err {
        Error::NodeNotRunning { socket } => assert_eq!(socket, config.socket_path),
        other => panic!("expected NodeNotRunning, got {other:?}"),
    }
}

#[tokio::test]
async fn connect_to_a_stale_socket_reports_node_not_running() {
    let (config, _dir) = temp_config();
    make_data_dir(&config);
    // A socket file left behind by a node that is no longer running.
    std::fs::write(&config.socket_path, b"stale").expect("write a stale socket file");

    let err = Client::connect(&config)
        .await
        .expect_err("the stale socket has no node behind it");

    assert!(matches!(err, Error::NodeNotRunning { .. }), "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_replaces_a_socket_left_by_an_unclean_exit() {
    let (config, _dir) = temp_config();
    make_data_dir(&config);

    // A real socket file, left by a node that was killed and so never removed it. Its
    // std::os::unix::net::UnixListener does not unlink on drop, which is the point.
    let leftover = std::os::unix::net::UnixListener::bind(&config.socket_path)
        .expect("bind a socket to leave behind");
    drop(leftover);
    assert!(config.socket_path.exists(), "the socket is left behind");

    // The lock is free, so this node may take the directory, and it clears the
    // leftover before anything can connect to it.
    let node = Node::spawn(config.clone())
        .await
        .expect("a free lock means this node may start");

    let client = Client::connect(&config)
        .await
        .expect("the new node answers on a socket it bound itself");
    assert_eq!(client.node_id(), node.id());

    node.shutdown().await.expect("shut node down");
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_reports_which_node_it_reached() {
    let node = TestNode::spawn().await;

    let client = node.client().await;

    assert_eq!(
        client.node_id(),
        node.id(),
        "Hello answered with the node's ID"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_hanging_up_does_not_stop_the_node() {
    let node = TestNode::spawn().await;

    let client = node.client().await;
    drop(client);

    // EOF is a client going away, not a request to stop.
    let again = node.client().await;
    assert_eq!(again.node_id(), node.id(), "the node still answers");
}

#[tokio::test(flavor = "multi_thread")]
async fn client_shutdown_stops_the_node() {
    let node = TestNode::spawn().await;
    let mut client = node.client().await;

    client
        .shutdown()
        .await
        .expect("the node answers the shutdown request");

    // The node itself woke up, which is what a foreground `noos daemon` waits for.
    tokio::time::timeout(Duration::from_secs(5), node.node.shutdown_requested())
        .await
        .expect("the request reached the node");

    let stopped = node.stop().await;

    // It stopped serving: the socket is gone, so the next command would have to start
    // a node rather than talk to this one.
    assert!(
        !stopped.config.socket_path.exists(),
        "a shut down node leaves no socket behind",
    );
    let err = Client::connect(&stopped.config)
        .await
        .expect_err("nothing answers any more");
    assert!(matches!(err, Error::NodeNotRunning { .. }), "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_removes_the_socket_and_leaves_the_state() {
    let node = TestNode::spawn().await;
    let id = node.id();

    let stopped = node.stop().await;

    assert!(
        !stopped.config.socket_path.exists(),
        "a clean shutdown removes {}",
        stopped.config.socket_path.display(),
    );

    let err = Client::connect(&stopped.config)
        .await
        .expect_err("there is no socket to connect to");
    assert!(matches!(err, Error::NodeNotRunning { .. }), "{err:?}");

    // The state is intact, so the next node in this directory is the same node.
    let again = stopped.start().await;
    assert_eq!(again.id(), id, "the key survived the shutdown");
}
