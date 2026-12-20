//! `noos start`: a node in the background, started once and then left alone.
//!
//! Each test runs the real binary in a `NOOS_HOME` of its own, and checks the node from
//! outside: the command that started it has exited by the time anything is asked.

use crate::common::{Noos, data_dir_is_taken, node_id, node_running};

/// How long a node signalled with its session must keep running to count as having survived:
/// one that SIGTERM stops is gone well before then.
#[cfg(unix)]
const SURVIVE: std::time::Duration = std::time::Duration::from_secs(2);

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

/// A node `noos start` started in the background keeps running when SIGHUP and then SIGTERM are
/// sent to every process of the session `noos start` ran in, as a terminal such as a herdr pane
/// does when it closes.
#[cfg(unix)]
#[test]
fn a_background_node_survives_its_session_getting_hup_and_term() {
    use crate::common::{output_in_new_session, signal_session};

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("start");
    let (session, output) = output_in_new_session(&run);
    assert!(output.status.success(), "noos start: {output:?}");
    assert!(
        node_running(run.config()),
        "a node answers after it returned"
    );

    signal_session(session, rustix::process::Signal::HUP);
    signal_session(session, rustix::process::Signal::TERM);

    let until = std::time::Instant::now() + SURVIVE;
    while std::time::Instant::now() < until {
        assert!(
            node_running(run.config()),
            "the node stopped after its session got SIGHUP and SIGTERM",
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("running\n")
        .stderr("");
}

/// SIGTERM sent to the process of a node `noos start` started in the background still stops it.
#[cfg(target_os = "linux")]
#[test]
fn a_background_node_stops_on_sigterm_to_its_process() {
    use crate::common::{node_processes, signal, wait_until};

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("start").assert().success();
    let nodes = node_processes(run.config());
    assert_eq!(nodes.len(), 1, "one node runs there: {nodes:?}");

    signal(nodes[0].pid, "TERM");

    wait_until("the node to exit", || {
        node_processes(run.config()).is_empty()
    });
    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("not running\n")
        .stderr("");
}
