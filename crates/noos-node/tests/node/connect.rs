//! The CLI side needs a running node: `Client::connect` reports its absence instead of
//! hanging or inventing one, and it is the `Hello` exchange that says a node is really
//! there.

use std::time::Duration;

#[cfg(unix)]
use noos_node::Node;
use noos_node::{
    Client, DEFAULT_ANNOUNCE_TIMEOUT, DEFAULT_JOIN_LIMIT, DEFAULT_PING_LIMIT, Error,
    JOIN_REQUEST_TIMEOUT, LOCAL_REQUEST_TIMEOUT, PING_REQUEST_TIMEOUT,
};

use crate::common::{TestNode, bounded, temp_config};

/// Make the data directory exist without running a node in it, so a test can put
/// something odd in it first.
#[cfg(unix)]
fn make_data_dir(config: &noos_node::Config) {
    std::fs::create_dir_all(&config.data_dir)
        .unwrap_or_else(|err| panic!("create {}: {err}", config.data_dir.display()));
}

/// The time a request gets belongs to the kind of request, and the node always answers
/// before the client gives up on it.
///
/// Checked through the constants rather than by waiting for a clock: a 5 second limit can
/// only be observed by wasting 5 seconds, and what has to stay true is the relationship —
/// a request a node answers from its own state gets seconds, a join that dials another node
/// gets far more, and the node's own join limit stays below the client's allowance for a
/// join, so the answer that says *why* a join failed is the node's rather than the client's.
#[tokio::test(flavor = "multi_thread")]
async fn local_requests_get_five_seconds_and_a_join_far_more() {
    assert_eq!(
        LOCAL_REQUEST_TIMEOUT,
        Duration::from_secs(5),
        "a request to a node on this machine is answered from memory",
    );
    assert_eq!(
        JOIN_REQUEST_TIMEOUT,
        Duration::from_secs(35),
        "a join dials another node, possibly through a relay",
    );
    assert_eq!(
        DEFAULT_JOIN_LIMIT,
        Duration::from_secs(30),
        "the node bounds a join itself, below the client's allowance",
    );
    assert!(
        JOIN_REQUEST_TIMEOUT > DEFAULT_JOIN_LIMIT,
        "so a join that gives up is reported by the node that gave up on it, not by a client \
         that stopped listening: {JOIN_REQUEST_TIMEOUT:?} vs {DEFAULT_JOIN_LIMIT:?}",
    );
    assert!(
        DEFAULT_JOIN_LIMIT > DEFAULT_ANNOUNCE_TIMEOUT,
        "and one join has room to tell its members and still answer: {DEFAULT_JOIN_LIMIT:?} \
         vs {DEFAULT_ANNOUNCE_TIMEOUT:?}",
    );
}

/// A ping is bounded by the node doing it, and the client allows it longer, as with a join.
///
/// A ping is a short exchange with a member that is either there or not, so it gets far less
/// room than a join does — and still more from the client than from the node, so that a ping
/// that fails is reported as the failure the node saw.
#[test]
fn a_ping_gets_its_own_limit_below_what_the_client_allows() {
    assert_eq!(
        DEFAULT_PING_LIMIT,
        Duration::from_secs(10),
        "a member may be on the far side of a relay, but a ping asks one node one question",
    );
    assert_eq!(
        PING_REQUEST_TIMEOUT,
        Duration::from_secs(15),
        "the client allows a ping more than the node allows itself",
    );
    assert!(
        PING_REQUEST_TIMEOUT > DEFAULT_PING_LIMIT,
        "so the node is the one that gives up, and reports which half of the exchange gave up \
         on it: {PING_REQUEST_TIMEOUT:?} vs {DEFAULT_PING_LIMIT:?}",
    );
    assert!(
        DEFAULT_PING_LIMIT < DEFAULT_JOIN_LIMIT,
        "and a ping is a smaller thing than a join: {DEFAULT_PING_LIMIT:?} vs \
         {DEFAULT_JOIN_LIMIT:?}",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_without_a_node_reports_node_not_running() {
    bounded(async {
        let (config, _dir) = temp_config();

        let err = Client::connect(&config)
            .await
            .expect_err("nothing is listening in this data dir");

        match err {
            Error::NodeNotRunning { socket } => assert_eq!(socket, config.socket_path),
            other => panic!("expected NodeNotRunning, got {other:?}"),
        }
    })
    .await;
}

// A file at the socket path: Windows nodes have a named pipe instead.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn connect_to_a_stale_socket_reports_node_not_running() {
    bounded(async {
        let (config, _dir) = temp_config();
        make_data_dir(&config);
        // A socket file left behind by a node that is no longer running.
        std::fs::write(&config.socket_path, b"stale").expect("write a stale socket file");

        let err = Client::connect(&config)
            .await
            .expect_err("the stale socket has no node behind it");

        assert!(matches!(err, Error::NodeNotRunning { .. }), "{err:?}");
    })
    .await;
}

// A file at the socket path: Windows nodes have a named pipe instead.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn connect_to_a_directory_at_the_socket_path_reports_node_not_running() {
    bounded(async {
        let (config, _dir) = temp_config();
        make_data_dir(&config);
        std::fs::create_dir(&config.socket_path).expect("leave a directory behind");

        let err = Client::connect(&config)
            .await
            .expect_err("a directory has no node behind it");

        assert!(matches!(err, Error::NodeNotRunning { .. }), "{err:?}");
    })
    .await;
}

// A file at the socket path: Windows nodes have a named pipe instead.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn spawn_replaces_an_empty_directory_at_the_socket_path() {
    bounded(async {
        let (config, _dir) = temp_config();
        make_data_dir(&config);
        std::fs::create_dir(&config.socket_path).expect("leave a directory behind");

        let node = Node::spawn(config.clone())
            .await
            .expect("an empty directory is a leftover this node clears");

        let client = Client::connect(&config)
            .await
            .expect("the new node answers on a socket it bound itself");
        assert_eq!(client.node_id(), node.id());

        node.shutdown().await.expect("shut node down");
    })
    .await;
}

// A file at the socket path: Windows nodes have a named pipe instead.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn spawn_keeps_a_directory_with_contents_at_the_socket_path() {
    bounded(async {
        let (config, _dir) = temp_config();
        make_data_dir(&config);
        std::fs::create_dir(&config.socket_path).expect("leave a directory behind");
        let kept = config.socket_path.join("kept");
        std::fs::write(&kept, b"mine").expect("put a file in it");

        let err = Node::spawn(config.clone())
            .await
            .expect_err("what is in the directory is not this node's to delete");

        assert!(matches!(err, Error::Io(_)), "{err:?}");
        assert_eq!(std::fs::read(&kept).expect("still there"), b"mine");
    })
    .await;
}

// A file at the socket path: Windows nodes have a named pipe instead.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn connect_replaces_a_socket_left_by_an_unclean_exit() {
    bounded(async {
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
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_reports_which_node_it_reached() {
    bounded(async {
        let node = TestNode::spawn().await;

        let client = node.client().await;

        assert_eq!(
            client.node_id(),
            node.id(),
            "Hello answered with the node's ID"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_hanging_up_does_not_stop_the_node() {
    bounded(async {
        let node = TestNode::spawn().await;

        let client = node.client().await;
        drop(client);

        // EOF is a client going away, not a request to stop.
        let again = node.client().await;
        assert_eq!(again.node_id(), node.id(), "the node still answers");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn client_shutdown_stops_the_node() {
    bounded(async {
        let node = TestNode::spawn().await;
        let mut client = node.client().await;

        client
            .shutdown()
            .await
            .expect("the node answers the shutdown request");

        // The node itself woke up, which is what `noos start --foreground` waits for.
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
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_removes_the_socket_and_leaves_the_state() {
    bounded(async {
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
    })
    .await;
}
