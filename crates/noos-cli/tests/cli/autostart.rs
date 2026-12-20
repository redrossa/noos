//! Auto-start: the commands that need a node start one in the background, say nothing
//! about it, and reuse the node that is already running.
//!
//! Every test here checks the node from outside the command that started it, which is
//! the point: the node is not its parent's child any more.

use crate::common::{Inviter, Noos, STRANGER_HEX, data_dir_is_taken, node_id, node_running};

/// What a command that starts its node is expected to answer, once it has.
enum Answer {
    /// Exit 0, and something on stdout.
    Prints,
    /// Exit 0, and nothing on stdout.
    Silent,
    /// Exit 1, nothing on stdout, and exactly this on stderr: the answer of the node it
    /// started, which says nothing about starting it.
    Fails(&'static str),
    /// The same with another exit code: `noos run`'s own failures exit 255.
    FailsWith(i32, &'static str),
}

/// The commands that need a node: name, the arguments they are run with, and what they
/// answer from a node that was just started.
///
/// A code is single-use, so each run needs one of its own from `inviter`, which is why this
/// is built per run rather than a table. A node that was just started is in no network, so
/// `noos leave` has nothing to leave, and `noos remove` nothing to remove from, and each says
/// so, and `noos net name` has no network to name. `noos start` is here because starting the node
/// is all it does, the same way.
fn node_commands(inviter: &Inviter) -> Vec<(&'static str, Vec<String>, Answer)> {
    #[allow(
        unused_mut,
        reason = "only Unix adds the commands that serve Unix sockets"
    )]
    let mut commands = vec![
        ("start", vec![], Answer::Silent),
        ("invite", vec![], Answer::Prints),
        ("join", vec![inviter.invite().to_string()], Answer::Silent),
        (
            "leave",
            vec![],
            Answer::Fails("noos: this node is not in a network\n"),
        ),
        (
            "remove",
            vec![STRANGER_HEX.to_string()],
            Answer::Fails("noos: this node is not in a network\n"),
        ),
        ("exposed", vec![], Answer::Silent),
        ("accept-runs", vec![], Answer::Silent),
        ("name", vec!["forge".to_owned()], Answer::Silent),
        (
            "net",
            vec!["name".to_owned()],
            Answer::Fails("noos: this node is not in a network\n"),
        ),
        (
            "net",
            vec!["name".to_owned(), "reno".to_owned()],
            Answer::Fails("noos: this node is not in a network\n"),
        ),
        (
            "net",
            vec!["name".to_owned(), "--clear".to_owned()],
            Answer::Fails("noos: this node is not in a network\n"),
        ),
        (
            "run",
            vec![
                STRANGER_HEX.to_string(),
                "--".to_owned(),
                "uname".to_owned(),
            ],
            Answer::FailsWith(255, "noos: this node is not in a network\n"),
        ),
        (
            "unexpose",
            vec!["web".to_owned()],
            Answer::Fails("noos: web is not exposed\n"),
        ),
    ];
    // Windows has no Unix sockets for these to offer or serve, so there they refuse to run
    // before they start anything: see `expose.rs`.
    #[cfg(unix)]
    commands.extend([
        (
            "expose",
            vec!["web".to_owned(), "web.sock".to_owned()],
            Answer::Silent,
        ),
        (
            "forward",
            vec![format!("{STRANGER_HEX}:web"), "web.sock".to_owned()],
            Answer::Fails("noos: this node is not in a network\n"),
        ),
    ]);
    commands
}

/// The commands that never start a node: there is nothing to show or ping without one, so the ID
/// they are run with only has to be an ID. `net.rs` and `ping.rs` check what they print when a
/// node is there.
const NO_NODE_COMMANDS: &[(&str, &[&str])] = &[("net", &[]), ("ping", &[STRANGER_HEX])];

#[test]
fn every_command_that_needs_a_node_starts_one_silently() {
    let inviter = Inviter::spawn();

    for (name, args, answer) in node_commands(&inviter) {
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

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        match answer {
            Answer::Prints | Answer::Silent => {
                assert!(output.status.success(), "`noos {name}` failed: {stderr}");
                assert!(
                    stderr.is_empty(),
                    "`noos {name}` said something about starting a node: {stderr}",
                );
            }
            Answer::Fails(expected) | Answer::FailsWith(_, expected) => {
                let code = match answer {
                    Answer::FailsWith(code, _) => code,
                    _ => 1,
                };
                assert_eq!(output.status.code(), Some(code), "`noos {name}`: {stderr}");
                assert_eq!(
                    stderr, expected,
                    "`noos {name}` said only its node's answer, nothing about starting it",
                );
            }
        }
        if matches!(answer, Answer::Prints) {
            assert!(!stdout.is_empty(), "`noos {name}` printed nothing");
        } else {
            assert!(
                stdout.is_empty(),
                "`noos {name}` printed something it should not have: {stdout}",
            );
        }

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

/// The node a command starts is `noos start --foreground`, run in the background: the same
/// program, so the node is whatever `noos` this is, and the same way of running a node a
/// person can run in a terminal. `--detach` only makes it start a session of its own.
#[cfg(target_os = "linux")]
#[test]
fn a_started_node_is_noos_start_in_the_foreground() {
    let mut run = crate::common::noos();
    run.arg("invite").assert().success();

    let nodes = crate::common::node_processes(run.config());
    let [node] = nodes.as_slice() else {
        panic!("one node runs after `noos invite`: {nodes:?}");
    };
    assert_eq!(
        node.args[1..],
        ["start", "--foreground", "--detach"],
        "{node:?}"
    );
    assert_eq!(
        std::fs::canonicalize(&node.args[0]).expect("the node's program exists"),
        std::fs::canonicalize(assert_cmd::cargo::cargo_bin!("noos")).expect("noos exists"),
        "the node runs the same binary",
    );
}

#[test]
fn a_second_command_reuses_the_node_that_is_already_running() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut first = Noos::in_dir(&dir);
    first.arg("invite").assert().success();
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
        // Starting a node means creating the data directory to write its log into,
        // so an absent directory means no node was started at all.
        assert!(
            !noos.config().data_dir.exists(),
            "`noos {name}` created {:?}",
            noos.config().data_dir,
        );
    }
}

/// Two commands that both find no node may both start one, but only one node is left
/// running: the other loses the data directory and exits, and its command still
/// succeeds against the node that won.
#[test]
fn two_commands_started_together_leave_exactly_one_node() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut one = Noos::in_dir(&dir);
    let mut two = Noos::in_dir(&dir);

    // `noos invite` rather than `noos leave`: whichever of the two the node answers first, an
    // invite works, where a leave would depend on whether the join had happened yet.
    let mut first = one.arg("invite").spawn();
    let mut second = two.args(["join", &inviter.invite().to_string()]).spawn();

    let first = first.wait();
    let second = second.wait();

    assert!(first.success(), "first `noos invite` failed");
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
