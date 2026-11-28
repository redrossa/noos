//! `noos start`: a node in the background, started once and then left alone.
//!
//! Each test runs the real binary in a `NOOS_HOME` of its own, and checks the node from
//! outside: the command that started it has exited by the time anything is asked.

use crate::common::{Noos, data_dir_is_taken, node_id, node_running};

/// `noos start` starts a node, says nothing, and returns while the node keeps running.
#[test]
fn start_starts_a_node_and_returns() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    assert!(!node_running(run.config()), "no node before the command");

    run.arg("start").assert().success().stdout("").stderr("");

    assert!(
        node_running(run.config()),
        "a node answers after it returned"
    );
    assert!(
        data_dir_is_taken(run.config()),
        "and it holds {:?}",
        run.config().data_dir,
    );
}

/// A second `noos start` finds the node running and leaves it be: silent, exit 0, and
/// still that one node.
#[test]
fn a_second_start_leaves_the_running_node_alone() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut first = Noos::in_dir(&dir);
    first.arg("start").assert().success();
    let id = node_id(first.config());

    let mut second = Noos::in_dir(&dir);
    second.arg("start").assert().success().stdout("").stderr("");

    assert_eq!(node_id(second.config()), id, "the same node answers");
    #[cfg(target_os = "linux")]
    {
        let nodes = crate::common::node_processes(second.config());
        assert_eq!(nodes.len(), 1, "one node runs there: {nodes:?}");
    }
}

/// A node stopped with `noos stop` starts again with `noos start`, as the same node: its
/// key stayed on disk.
#[test]
fn start_after_stop_is_the_same_node() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("start").assert().success();
    let id = node_id(run.config());

    run.reset_args().arg("stop").assert().success();
    assert!(!node_running(run.config()), "stopped");

    run.reset_args()
        .arg("start")
        .assert()
        .success()
        .stdout("")
        .stderr("");

    assert_eq!(node_id(run.config()), id, "a restart keeps the stored key");
}
