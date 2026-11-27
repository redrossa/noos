//! `noos daemon`: a node in the foreground, which stops on a signal or on a shutdown
//! request and leaves nothing behind.

use predicates::prelude::*;

use crate::common::{Noos, Spec, node_id, node_running, shutdown_node};

/// Every command that runs the node in the foreground exits 0 on SIGTERM and removes its
/// socket.
#[test]
fn every_foreground_command_stops_on_sigterm() {
    let foreground: Vec<_> = Spec::foreground().map(|spec| spec.name).collect();
    assert!(
        !foreground.is_empty(),
        "SPECS marks no command as foreground, so daemon.rs covers nothing",
    );

    for name in foreground {
        let dir = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut daemon = Noos::in_dir(&dir);
        let mut command = daemon.arg(name).spawn();

        // Connected means ready: the socket exists and answers with a node ID, which
        // is the same signal `noos` waits for before it counts a node as started.
        daemon.client();

        command.signal("TERM");
        let status = command.wait();

        assert!(
            status.success(),
            "`noos {name}` should exit 0 after SIGTERM: {status:?}",
        );
        assert!(
            !daemon.config().socket_path.exists(),
            "`noos {name}` left {} behind",
            daemon.config().socket_path.display(),
        );
        assert!(
            !node_running(daemon.config()),
            "nothing should answer after `noos {name}` exits",
        );
    }
}

/// Closing the terminal that started a node must not kill it, so `noos daemon` catches
/// SIGHUP and drops it.
#[test]
fn the_daemon_ignores_sighup() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut daemon = Noos::in_dir(&dir);
    let mut command = daemon.arg("daemon").spawn();

    let id = daemon.client().node_id();

    command.signal("HUP");

    assert!(
        command.try_wait().is_none(),
        "SIGHUP must not stop the node",
    );
    assert_eq!(daemon.client().node_id(), id, "the same node answers");

    command.signal("TERM");
    let status = command.wait();
    assert!(status.success(), "{status:?}");
}

/// A `Shutdown` request is another way to stop a running node, and it exits 0 too.
#[test]
fn a_shutdown_request_stops_the_daemon() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut daemon = Noos::in_dir(&dir);
    let mut command = daemon.arg("daemon").spawn();

    daemon.client();
    shutdown_node(daemon.config()).expect("the daemon answers the shutdown request");

    let status = command.wait();
    assert!(status.success(), "`noos daemon` should exit 0: {status:?}");
    assert!(
        !daemon.config().socket_path.exists(),
        "`noos daemon` left {} behind",
        daemon.config().socket_path.display(),
    );
}

/// Two daemons cannot share a data directory: the second says so and fails, while the
/// first keeps running.
#[test]
fn daemon_refuses_to_share_a_data_dir() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut first = Noos::in_dir(&dir);
    let mut command = first.arg("daemon").spawn();
    let id = node_id(first.config());

    let mut second = Noos::in_dir(&dir);
    second
        .arg("daemon")
        .assert()
        .failure()
        .stderr(predicate::str::contains("already running"));

    // The first daemon is still the node this directory belongs to.
    assert_eq!(node_id(first.config()), id);

    first.stop_node();
    let status = command.wait();
    assert!(status.success(), "{status:?}");
}

/// The node's key is on disk, so the next daemon in the same directory is the same
/// node, which is what makes its node ID stable.
#[test]
fn daemon_keeps_the_same_node_id_across_restarts() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut first = Noos::in_dir(&dir);
    let mut command = first.arg("daemon").spawn();
    let id = first.client().node_id();
    command.signal("TERM");
    command.wait();

    let mut again = Noos::in_dir(&dir);
    let mut command = again.arg("daemon").spawn();
    let same = again.client().node_id();
    command.signal("TERM");
    command.wait();

    assert_eq!(same, id, "a restart keeps the stored key");
}
