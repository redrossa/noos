use std::time::{Duration, Instant};

use noos_cli::App;

use crate::common::{LocalNode, Noos, data_dir_is_taken, node_running};

#[test]
fn stop_stops_the_node() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("start").assert().success();
    #[cfg(target_os = "linux")]
    let pids: Vec<_> = crate::common::node_processes(run.config())
        .iter()
        .map(|node| node.pid)
        .collect();

    run.reset_args()
        .arg("stop")
        .assert()
        .success()
        .stdout("")
        .stderr("");

    let config = run.config();
    assert!(
        !config.socket_path.exists(),
        "the socket {} is gone",
        config.socket_path.display(),
    );
    assert!(!node_running(config), "nothing answers");
    assert!(!data_dir_is_taken(config), "the data directory is free");
    #[cfg(target_os = "linux")]
    {
        assert_eq!(pids.len(), 1, "`noos start` left one node running");
        crate::common::wait_until("the node's process to exit", || {
            crate::common::node_processes(config).is_empty()
        });
    }
}

#[test]
fn stop_with_no_node_running_does_nothing() {
    let mut run = crate::common::noos();

    run.arg("stop").assert().success().stdout("").stderr("");

    assert!(!node_running(run.config()), "no node was started");
    assert!(
        !run.config().data_dir.exists(),
        "nothing was created in {:?}",
        run.config().data_dir,
    );
}

#[test]
fn a_node_that_does_not_stop_is_reported() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let node = LocalNode::in_dir(&dir);
    let limit = Duration::from_millis(200);

    let started = Instant::now();
    let err = App::new()
        .stop_node(node.config(), limit)
        .expect_err("the node is still running");
    let waited = started.elapsed();

    assert_eq!(err.to_string(), "the node did not stop");
    assert!(waited >= limit, "it gave up early, after {waited:?}");
    assert!(
        waited < limit + Duration::from_secs(1),
        "it waited {waited:?}, well past its limit",
    );
    assert!(
        data_dir_is_taken(node.config()),
        "the node really is still there",
    );

    drop(node);
}
