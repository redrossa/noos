//! The CLI side needs a running node: `Client::connect` reports its absence
//! instead of hanging or inventing one.

use noos_node::{Client, Error};

use crate::common::temp_config;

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
    // A socket file left behind by a node that is no longer running.
    std::fs::write(&config.socket_path, b"stale").expect("write a stale socket file");

    let err = Client::connect(&config)
        .await
        .expect_err("the stale socket has no node behind it");

    assert!(matches!(err, Error::NodeNotRunning { .. }), "{err:?}");
}
