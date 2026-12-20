use noos_node::{Client, Config, Error as NodeError, NodeId};
use predicates::prelude::*;
use predicates::str::contains;

use crate::common::{
    Inviter, LocalNode, Noos, STRANGER_HEX, block_on, help_section, joined_node, listed, network,
    node_id, node_running, noos, wait_until,
};

const NOT_IN_A_NETWORK: &str = "noos: this node is not in a network\n";

const REMOVE_SELF: &str = "noos: this node can't remove itself; run noos leave\n";

const REMOVED: &str = "noos: this node was removed from that network\n";

fn remove_from(config: &Config, node: NodeId) -> Result<(), NodeError> {
    block_on(async {
        let mut client = Client::connect(config).await?;
        client.remove(node).await
    })
}

fn ping_from(config: &Config, node: NodeId) -> Result<(), NodeError> {
    block_on(async {
        let mut client = Client::connect(config).await?;
        client.ping(node).await.map(drop)
    })
}

fn stdout_of(run: &mut Noos, args: &[&str]) -> String {
    let output = run
        .reset_args()
        .args(args)
        .output()
        .expect("run the noos binary");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "`noos {}` failed: {stderr}",
        args.join(" ")
    );
    assert!(
        stderr.is_empty(),
        "`noos {}` said: {stderr}",
        args.join(" ")
    );

    String::from_utf8(output.stdout).expect("UTF-8 output")
}

#[test]
fn removing_a_member_prints_nothing_and_stops_listing_it() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);
    let this_node = node_id(run.config());
    let member = inviter.id();

    ping_from(inviter.config(), this_node).expect("the member reaches this node");
    if cfg!(target_os = "linux") {
        wait_until("this node to have the member's hardware", || {
            let resources = stdout_of(&mut run, &["resources"]);
            resources.contains(&member.to_string()) && !resources.contains("\n  unknown\n")
        });
    }

    run.reset_args()
        .args(["remove", &member.to_string()])
        .assert()
        .success()
        .stdout("")
        .stderr("");

    let net = stdout_of(&mut run, &["net"]);
    assert!(
        !net.contains(&member.to_string()),
        "`noos net` still lists the removed member:\n{net}",
    );
    assert!(
        net.starts_with("network  "),
        "this node is still in its network:\n{net}",
    );
    assert_eq!(net.lines().count(), 2, "only the network and self:\n{net}");

    let resources = stdout_of(&mut run, &["resources"]);
    assert!(
        !resources.contains(&member.to_string()),
        "`noos resources` still lists the removed member:\n{resources}",
    );
    assert_eq!(
        resources.lines().next(),
        Some(format!("{this_node} (self)").as_str()),
        "{resources}",
    );

    match ping_from(inviter.config(), this_node) {
        Err(NodeError::Rejected { node, .. }) => assert_eq!(node, this_node),
        other => panic!("this node should refuse the removed member's ping, got {other:?}"),
    }
}

#[test]
fn the_other_members_learn_of_a_removal_within_10_seconds() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);
    let this_node = node_id(run.config());

    let removed = LocalNode::spawn();
    removed.join(&inviter);
    wait_until("this node to list the new member", || {
        listed(&network(run.config())).contains(&removed.id())
    });

    run.reset_args()
        .args(["remove", &removed.id().to_string()])
        .assert()
        .success()
        .stdout("")
        .stderr("");

    wait_until("the other member to stop listing the removed node", || {
        !listed(&network(inviter.config())).contains(&removed.id())
    });
    assert!(
        listed(&network(inviter.config())).contains(&this_node),
        "the other member still lists the node that removed it",
    );

    match ping_from(removed.config(), inviter.id()) {
        Err(NodeError::Rejected { node, .. }) => assert_eq!(node, inviter.id()),
        other => panic!("the other member should refuse the removed node, got {other:?}"),
    }
}

#[test]
fn a_removed_node_still_lists_its_members_and_its_pings_are_refused() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);
    let this_node = node_id(run.config());
    let member = inviter.id();

    stdout_of(&mut run, &["ping", &member.to_string()]);

    remove_from(inviter.config(), this_node).expect("the member removes this node");

    run.reset_args()
        .args(["ping", &member.to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!("noos: {member} refused the ping\n"));

    let net = stdout_of(&mut run, &["net"]);
    assert!(
        net.contains(&format!("member   {member}")),
        "the removed node still lists the member:\n{net}",
    );
    let resources = stdout_of(&mut run, &["resources"]);
    assert!(
        resources.contains(&format!("\n{member}\n")),
        "the removed node still lists the member's hardware:\n{resources}",
    );
}

#[test]
fn a_removed_node_cannot_join_the_network_again() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);
    let this_node = node_id(run.config());

    let before = inviter.invite();
    remove_from(inviter.config(), this_node).expect("the member removes this node");

    run.reset_args()
        .args(["join", &before.to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: this node is already in a network; run noos leave first\n");
    run.reset_args()
        .arg("leave")
        .assert()
        .success()
        .stdout("")
        .stderr("");

    for when in ["before", "after"] {
        let code = match when {
            "before" => before.clone(),
            _ => inviter.invite(),
        };
        run.reset_args()
            .args(["join", &code.to_string()])
            .assert()
            .code(1)
            .stdout("")
            .stderr(REMOVED);

        run.reset_args()
            .arg("net")
            .assert()
            .success()
            .stdout("not in a network\n")
            .stderr("");
        assert!(
            !listed(&network(inviter.config())).contains(&this_node),
            "a join with an invite made {when} the removal enrolled the removed node",
        );
    }
}

#[test]
fn removing_with_no_network_says_so() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let _node = LocalNode::in_dir(&dir);

    let mut run = Noos::in_dir(&dir);
    run.args(["remove", STRANGER_HEX])
        .assert()
        .code(1)
        .stdout("")
        .stderr(NOT_IN_A_NETWORK);

    assert!(
        network(run.config()).network.is_none(),
        "and it is still in no network",
    );
}

#[test]
fn removing_a_node_that_is_not_a_member_says_so() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);

    run.reset_args()
        .args(["remove", STRANGER_HEX])
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!(
            "noos: {STRANGER_HEX} is not a member of this network\n"
        ));

    assert!(
        listed(&network(run.config())).contains(&inviter.id()),
        "nothing changed: the member is still listed",
    );
}

#[test]
fn removing_a_member_twice_says_it_is_not_a_member() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);
    let member = inviter.id();

    run.reset_args()
        .args(["remove", &member.to_string()])
        .assert()
        .success();

    run.reset_args()
        .args(["remove", &member.to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!("noos: {member} is not a member of this network\n"));
}

#[test]
fn removing_this_node_says_to_run_leave() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);
    let this_node = node_id(run.config());

    run.reset_args()
        .args(["remove", &this_node.to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(REMOVE_SELF);

    let after = network(run.config());
    assert!(after.network.is_some(), "still in the network: {after:?}");
    assert!(
        listed(&after).contains(&inviter.id()),
        "nothing changed: {after:?}"
    );
    assert!(
        listed(&network(inviter.config())).contains(&this_node),
        "and the member still lists this node",
    );
}

#[test]
fn removing_this_node_with_no_network_says_it_is_in_no_network() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let _node = LocalNode::in_dir(&dir);

    let mut run = Noos::in_dir(&dir);
    let this_node = node_id(run.config());
    run.args(["remove", &this_node.to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(NOT_IN_A_NETWORK);
}

#[test]
fn a_value_that_is_not_a_node_id_is_a_usage_error() {
    let upper = STRANGER_HEX[..10].to_uppercase();

    for args in [
        vec!["remove", "Abc123"],
        vec!["remove", upper.as_str()],
        vec!["remove", "forge-"],
        vec!["remove", "abcdefghijklmnopqrstuvwxyz0123456"],
        vec!["remove", ""],
        vec!["remove", "--", "-starts-with-dash"],
    ] {
        let mut run = Noos::new();
        run.args(&args)
            .assert()
            .code(2)
            .stdout("")
            .stderr(contains("error:").and(contains("invalid value")))
            .stderr(contains("'<NODE_ID>'"))
            .stderr(contains("For more information, try '--help'."));

        assert!(
            !node_running(run.config()),
            "`noos {}` started a node",
            args.join(" "),
        );
        assert!(
            !run.config().data_dir.exists(),
            "`noos {}` created {:?}",
            args.join(" "),
            run.config().data_dir,
        );
    }
}

#[test]
fn removing_with_no_node_running_starts_one() {
    let mut run = noos();
    assert!(!node_running(run.config()), "no node before the command");

    run.args(["remove", STRANGER_HEX])
        .assert()
        .code(1)
        .stdout("")
        .stderr(NOT_IN_A_NETWORK);

    assert!(
        node_running(run.config()),
        "`noos remove` started a node, and left it running",
    );
}

#[test]
fn help_lists_remove_in_alphabetical_order() {
    let output = noos().arg("--help").output().expect("run the noos binary");
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).expect("UTF-8 help");

    assert!(
        help.lines()
            .any(|line| line == "  remove       Remove a member from this network"),
        "`noos --help` should list `remove` aligned with the other commands:\n{help}",
    );

    let names: Vec<String> = help_section(&help, "Commands:")
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| name != "help")
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "commands in alphabetical order");
    let at = names.iter().position(|name| name == "remove");
    assert_eq!(
        at.map(|at| (&names[at - 1][..], &names[at + 1][..])),
        Some(("ping", "resources")),
        "{names:?}",
    );
}
