//! Auto-start: the commands that need a node start one in the background, say nothing
//! about it, and reuse the node that is already running.
//!
//! Every test here checks the node from outside the command that started it, which is
//! the point: the daemon is not its parent's child any more.

use crate::common::{Inviter, Noos, STRANGER_HEX, data_dir_is_taken, node_id, node_running};

/// The commands that need a node: name, the arguments they are run with, and whether they
/// are expected to print anything.
///
/// A code is single-use, so each run needs one of its own from `inviter`. `noos join`
/// prints nothing when it works, which is the other reason this is built per run rather
/// than a table: its expectation is the opposite of the other two.
fn node_commands(inviter: &Inviter) -> Vec<(&'static str, Vec<String>, bool)> {
    vec![
        ("invite", vec![], true),
        ("join", vec![inviter.invite().to_string()], false),
        ("leave", vec![], true),
    ]
}

/// The commands that never start a node: there is nothing to show or ping without one, so the ID
/// they are run with only has to be an ID. `net.rs` and `ping.rs` check what they print when a
/// node is there.
const NO_NODE_COMMANDS: &[(&str, &[&str])] = &[("net", &[]), ("ping", &[STRANGER_HEX])];

#[test]
fn every_command_that_needs_a_node_starts_one_silently() {
    let inviter = Inviter::spawn();

    for (name, args, prints) in node_commands(&inviter) {
        let dir = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut noos = Noos::in_dir(&dir);

        assert!(
            !node_running(noos.config()),
            "no node should be running before `noos {name}`",
        );

        let output = noos
            .arg(name)
            .args(&args)
            .output()
            .expect("run the noos binary");

        assert!(
            output.status.success(),
            "`noos {name}` failed: {}",
            String::from_utf8_lossy(&output.stderr),
        );
        if prints {
            assert!(!output.stdout.is_empty(), "`noos {name}` printed nothing",);
        } else {
            assert!(
                output.stdout.is_empty(),
                "`noos {name}` printed something it should not have: {}",
                String::from_utf8_lossy(&output.stdout),
            );
        }
        assert!(
            output.stderr.is_empty(),
            "`noos {name}` said something about starting a node: {}",
            String::from_utf8_lossy(&output.stderr),
        );

        // The command has exited, and its node did not: the socket answers with a node
        // ID, which is what the next command would find.
        let id = node_id(noos.config());
        assert!(
            node_running(noos.config()),
            "`noos {name}` left no node running",
        );
        assert!(
            data_dir_is_taken(noos.config()),
            "the node {id} should still hold {:?}",
            noos.config().data_dir,
        );
    }
}

#[test]
fn a_second_command_reuses_the_node_that_is_already_running() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut first = Noos::in_dir(&dir);
    first.arg("leave").assert().success();
    let id = node_id(first.config());

    let mut second = Noos::in_dir(&dir);
    second
        .args(["join", &inviter.invite().to_string()])
        .assert()
        .success();

    // Same node, not a second one: the directory is still held by one node, which is
    // all a running node can be, since a node that cannot take the lock exits.
    assert_eq!(node_id(second.config()), id, "the same node answers");
    assert!(data_dir_is_taken(second.config()));
}

#[test]
fn net_and_ping_never_start_a_node() {
    for (name, args) in NO_NODE_COMMANDS {
        let dir = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut noos = Noos::in_dir(&dir);

        // There is no node, and they are not the command that starts one, so that is the answer.
        noos.arg(name)
            .args(*args)
            .assert()
            .code(1)
            .stdout("")
            .stderr("noos: the node is not running\n");

        assert!(
            !node_running(noos.config()),
            "`noos {name}` started a node in {:?}",
            noos.config().data_dir,
        );
        // Starting a daemon means creating the data directory to write its log into,
        // so an absent directory means no daemon was started at all.
        assert!(
            !noos.config().data_dir.exists(),
            "`noos {name}` created {:?}",
            noos.config().data_dir,
        );
    }
}

/// Two commands that both find no node may both start one, but only one daemon is left
/// running: the other loses the data directory and exits, and its command still
/// succeeds against the node that won.
#[test]
fn two_commands_started_together_leave_exactly_one_daemon() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut one = Noos::in_dir(&dir);
    let mut two = Noos::in_dir(&dir);

    let mut first = one.arg("leave").spawn();
    let mut second = two.args(["join", &inviter.invite().to_string()]).spawn();

    let first = first.wait();
    let second = second.wait();

    assert!(first.success(), "first `noos leave` failed");
    assert!(second.success(), "second `noos join` failed");

    let config = one.config();
    let id = node_id(config);
    assert!(
        data_dir_is_taken(config),
        "one node should hold {:?}",
        config.data_dir,
    );

    // And it is one node, not two sharing a key and a socket: both commands that asked
    // for a node are talking to the same one.
    assert_eq!(node_id(two.config()), id);
}
