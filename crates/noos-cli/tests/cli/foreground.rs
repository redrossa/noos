//! `noos start --foreground`: a node in this terminal, which stops on a signal or on a
//! shutdown request and leaves nothing behind.
//!
//! Signals are Unix's, so the tests that send one are too. Ctrl+C on Windows is a console
//! event rather than a signal, and `windows.rs` presses it.

use predicates::prelude::*;

#[cfg(unix)]
use crate::common::node_running;
use crate::common::{Noos, node_id, shutdown_node};

/// The command under test.
const FOREGROUND: [&str; 2] = ["start", "--foreground"];

/// A foreground node exits 0 on SIGTERM and removes its socket.
#[cfg(unix)]
#[test]
fn a_foreground_node_stops_on_sigterm() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut node = Noos::in_dir(&dir);
    let mut command = node.args(FOREGROUND).spawn();

    // Connected means ready: the socket exists and answers with a node ID, which is the
    // same signal `noos` waits for before it counts a node as started.
    node.client();

    command.signal("TERM");
    let status = command.wait();

    assert!(
        status.success(),
        "it should exit 0 after SIGTERM: {status:?}"
    );
    assert!(
        !node.config().socket_path.exists(),
        "it left {} behind",
        node.config().socket_path.display(),
    );
    assert!(
        !node_running(node.config()),
        "nothing should answer after it exits",
    );
}

/// A foreground node exits 0 on Ctrl+C, SIGINT, too.
#[cfg(unix)]
#[test]
fn a_foreground_node_stops_on_ctrl_c() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut node = Noos::in_dir(&dir);
    let mut command = node.args(FOREGROUND).spawn();

    node.client();

    command.signal("INT");
    let status = command.wait();

    assert!(
        status.success(),
        "it should exit 0 after SIGINT: {status:?}"
    );
    assert!(
        !node_running(node.config()),
        "nothing should answer after it exits",
    );
}

/// Closing the terminal that started a node must not kill it, so a foreground node
/// catches SIGHUP and drops it.
#[cfg(unix)]
#[test]
fn a_foreground_node_ignores_sighup() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut node = Noos::in_dir(&dir);
    let mut command = node.args(FOREGROUND).spawn();

    let id = node.client().node_id();

    command.signal("HUP");

    assert!(
        command.try_wait().is_none(),
        "SIGHUP must not stop the node",
    );
    assert_eq!(node.client().node_id(), id, "the same node answers");

    command.signal("TERM");
    let status = command.wait();
    assert!(status.success(), "{status:?}");
}

/// A `Shutdown` request is another way to stop a running node, and it exits 0 too.
#[test]
fn a_shutdown_request_stops_a_foreground_node() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut node = Noos::in_dir(&dir);
    let mut command = node.args(FOREGROUND).spawn();

    node.client();
    shutdown_node(node.config()).expect("the node answers the shutdown request");

    let status = command.wait();
    assert!(status.success(), "it should exit 0: {status:?}");
    assert!(
        !node.config().socket_path.exists(),
        "it left {} behind",
        node.config().socket_path.display(),
    );
}

/// `noos stop` stops a foreground node the same way, and the terminal it runs in gets its
/// prompt back with exit 0.
#[test]
fn noos_stop_stops_a_foreground_node() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut node = Noos::in_dir(&dir);
    let mut command = node.args(FOREGROUND).spawn();
    node.client();

    Noos::in_dir(&dir)
        .arg("stop")
        .assert()
        .success()
        .stdout("")
        .stderr("");

    let status = command.wait();
    assert!(status.success(), "it should exit 0: {status:?}");
}

/// Two nodes cannot share a data directory: a second foreground node says so and fails,
/// while the first keeps running. Only `noos start` without the flag counts a running
/// node as done; this one was asked to run here, and cannot.
#[test]
fn a_foreground_node_refuses_to_share_a_data_dir() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut first = Noos::in_dir(&dir);
    let mut command = first.args(FOREGROUND).spawn();
    let id = node_id(first.config());

    let mut second = Noos::in_dir(&dir);
    second
        .args(FOREGROUND)
        .assert()
        .failure()
        .stderr(predicate::str::contains("already running"));

    // The first node is still the node this directory belongs to.
    assert_eq!(node_id(first.config()), id);

    first.stop_node();
    let status = command.wait();
    assert!(status.success(), "{status:?}");
}

/// The node's key is on disk, so the next node in the same directory is the same node,
/// which is what makes its node ID stable.
#[cfg(unix)]
#[test]
fn a_foreground_node_keeps_the_same_node_id_across_restarts() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut first = Noos::in_dir(&dir);
    let mut command = first.args(FOREGROUND).spawn();
    let id = first.client().node_id();
    command.signal("TERM");
    command.wait();

    let mut again = Noos::in_dir(&dir);
    let mut command = again.args(FOREGROUND).spawn();
    let same = again.client().node_id();
    command.signal("TERM");
    command.wait();

    assert_eq!(same, id, "a restart keeps the stored key");
}
