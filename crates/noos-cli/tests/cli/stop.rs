//! `noos stop`: the node goes away, and the command returns once it has.
//!
//! "Gone" is checked from outside, the ways the next command would find out: nothing
//! answers on the socket, the socket file is gone, the data directory is free for a new
//! node, and on Linux no process runs in that `NOOS_HOME` any more.

use std::time::{Duration, Instant};

use noos_cli::App;

use crate::common::{LocalNode, Noos, data_dir_is_taken, node_running};

/// `noos stop` stops a node `noos start` started: exit 0, nothing printed, and the node
/// is gone by the time it returns.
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
    // The node lets its directory go just before its process ends, so the end is waited for
    // rather than expected the instant `noos stop` returns.
    #[cfg(target_os = "linux")]
    {
        assert_eq!(pids.len(), 1, "`noos start` left one node running");
        crate::common::wait_until("the node's process to exit", || {
            crate::common::node_processes(config).is_empty()
        });
    }
}

/// With no node running there is nothing to stop, which is what `noos stop` was for:
/// exit 0, nothing printed, and no node started to have something to stop.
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

/// A node that answers the shutdown request and then keeps running is reported once the limit
/// has passed, in the words `noos` prints after `noos: `.
///
/// A node inside this test is that node: a `noos_node::Node` only stops when its owner calls
/// `shutdown`, and this test never does until the wait has given up. The wait is called here
/// rather than through the binary so that it can be given a limit short enough not to slow the
/// suite down; `noos stop` gives it about 5 seconds.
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
    // It stopped answering requests once it took the shutdown request, but it still holds its
    // data directory, which is what "did not stop" is about.
    assert!(
        data_dir_is_taken(node.config()),
        "the node really is still there",
    );

    drop(node);
}
