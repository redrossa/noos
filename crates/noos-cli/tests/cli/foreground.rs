use predicates::prelude::*;

#[cfg(unix)]
use crate::common::node_running;
use crate::common::{Noos, node_id, shutdown_node};

const FOREGROUND: [&str; 2] = ["start", "--foreground"];

#[cfg(unix)]
#[test]
fn a_foreground_node_stops_on_sigterm() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut node = Noos::in_dir(&dir);
    let mut command = node.args(FOREGROUND).spawn();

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

    assert_eq!(node_id(first.config()), id);

    first.stop_node();
    let status = command.wait();
    assert!(status.success(), "{status:?}");
}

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
