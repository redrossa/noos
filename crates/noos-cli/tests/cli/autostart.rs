use crate::common::{Inviter, Noos, STRANGER_HEX, data_dir_is_taken, node_id, node_running};

enum Answer {
    Prints,
    Silent,
    Fails(&'static str),
    FailsWith(i32, &'static str),
}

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

    assert_eq!(node_id(second.config()), id, "the same node answers");
    assert!(data_dir_is_taken(second.config()));
}

#[test]
fn net_and_ping_never_start_a_node() {
    for (name, args) in NO_NODE_COMMANDS {
        let dir = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut noos = Noos::in_dir(&dir);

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
        assert!(
            !noos.config().data_dir.exists(),
            "`noos {name}` created {:?}",
            noos.config().data_dir,
        );
    }
}

#[test]
fn two_commands_started_together_leave_exactly_one_node() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut one = Noos::in_dir(&dir);
    let mut two = Noos::in_dir(&dir);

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

    assert_eq!(node_id(two.config()), id);
}
