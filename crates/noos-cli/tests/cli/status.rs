//! `noos status`: whether a node runs in this `NOOS_HOME`, asked without starting one.
//!
//! The answer is the data directory's lock, which a node holds for as long as its process
//! runs, so a socket file a killed node left behind does not count as a node.

use crate::common::{LocalNode, Noos, noos};

/// With nothing running the answer is `not running`, exit 0, and no node was started to
/// give a different one.
#[test]
fn status_with_no_node_is_not_running() {
    let mut run = noos();

    run.arg("status")
        .assert()
        .success()
        .stdout("not running\n")
        .stderr("");

    assert!(
        !run.config().data_dir.exists(),
        "`noos status` created {:?}",
        run.config().data_dir,
    );
}

/// A node `noos start` started is `running`, and once `noos stop` returns it is not.
#[test]
fn status_follows_start_and_stop() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);

    run.arg("start").assert().success();
    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("running\n")
        .stderr("");

    run.reset_args().arg("stop").assert().success();
    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("not running\n")
        .stderr("");
}

/// Any node in the directory counts, not only one `noos start` made: here one runs in the
/// test's own process.
#[test]
fn a_node_in_another_process_is_running() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let _node = LocalNode::in_dir(&dir);

    Noos::in_dir(&dir)
        .arg("status")
        .assert()
        .success()
        .stdout("running\n");
}

/// A killed node leaves its socket file behind. That file is no node, so `noos status`
/// does not report one.
#[cfg(unix)]
#[test]
fn a_leftover_socket_file_is_not_running() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("start").assert().success();
    run.reset_args().arg("stop").assert().success();
    let socket = run.config().socket_path.clone();
    std::fs::write(&socket, b"").expect("leave a socket file behind");

    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("not running\n");
}
