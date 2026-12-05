//! `noos remove`, end to end: what it exits with and prints, what its node holds afterwards, what
//! the other members learn, and what the node it removed can still do.
//!
//! The node that runs `noos remove` is either a node a `noos join` started, the way a person's node
//! would be, or a node inside the test ([`LocalNode`], [`Inviter`]) when the test needs to ask it
//! things a `noos` command cannot. The node removed is the other way round wherever the test needs
//! to look at the removed node through `noos`.

use noos_node::{Client, Config, Error as NodeError, NodeId};
use predicates::prelude::*;
use predicates::str::contains;

use crate::common::{
    Inviter, LocalNode, Noos, STRANGER_HEX, block_on, help_section, joined_node, listed, network,
    node_id, node_running, noos, wait_until,
};

/// What `noos remove` says on a node that is in no network.
const NOT_IN_A_NETWORK: &str = "noos: this node is not in a network\n";

/// What `noos remove` says when it is given this node's own ID.
const REMOVE_SELF: &str = "noos: this node can't remove itself; run noos leave\n";

/// What `noos join` says on a node that was removed from the network the invite is for.
const REMOVED: &str = "noos: this node was removed from that network\n";

/// Ask the node in `config` to remove `node`, the way `noos remove` asks it.
fn remove_from(config: &Config, node: NodeId) -> Result<(), NodeError> {
    block_on(async {
        let mut client = Client::connect(config).await?;
        client.remove(node).await
    })
}

/// Ask the node in `config` to ping `node`, the way `noos ping` asks it.
fn ping_from(config: &Config, node: NodeId) -> Result<(), NodeError> {
    block_on(async {
        let mut client = Client::connect(config).await?;
        client.ping(node).await.map(drop)
    })
}

/// Run `noos <args>` and return its stdout, failing the test if it did not exit 0 silently on
/// stderr.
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

/// `noos remove <member>` prints nothing and exits 0. Right after it, this node's `noos net` and
/// `noos resources` no longer list the member, and this node refuses the member's ping as it
/// refuses a node that was never a member.
#[test]
fn removing_a_member_prints_nothing_and_stops_listing_it() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);
    let this_node = node_id(run.config());
    let member = inviter.id();

    // The member holds a connection to this node, and this node has the member's hardware, so
    // what removing forgets is there to forget. Only on Linux is a machine read fast enough to
    // wait for: elsewhere a node may take longer to read its own than this test waits.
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

/// The other members learn of a removal from the node that made it: within 10 seconds, a member
/// that was in the network with both stops listing the removed node and refuses it.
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

/// The removed node isn't told. It keeps listing the members it knew in `noos net` and `noos
/// resources`, and a member that knows of the removal refuses its ping, which `noos ping` reports
/// as it does for a member that doesn't list this node.
#[test]
fn a_removed_node_still_lists_its_members_and_its_pings_are_refused() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);
    let this_node = node_id(run.config());
    let member = inviter.id();

    // A connection the removed node holds to the member from before the removal does not carry
    // its pings past it.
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

/// A removed node never joins that network again: after `noos leave`, which works as before, a
/// join with an invite from a member that knows of the removal fails, says why, and changes
/// nothing. That holds for an invite made before the removal and for one made after it.
#[test]
fn a_removed_node_cannot_join_the_network_again() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);
    let this_node = node_id(run.config());

    let before = inviter.invite();
    remove_from(inviter.config(), this_node).expect("the member removes this node");

    // It still counts itself in the network, so it leaves first, as on `main`.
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

    // The invite made before the removal is still the one the member holds, until the next one
    // replaces it.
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

/// A node in no network has no member to remove: exit 1, one line on stderr, and nothing changes.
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

/// A node ID this node does not list is not a member to remove, and the message names it in full.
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

/// A member removed once is not a member any more, so removing it again is the same failure as
/// removing a stranger.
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

/// A node can't remove itself, and is told what does what it asked: `noos leave`. Nothing changes.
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

/// This node's own ID on a node in no network: the first failure in the issue's order is that
/// there is no network.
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

/// An argument that is not a full node ID never reaches a node: it is clap's usage error, exit 2,
/// and no node is started for it. A short ID is refused like nonsense.
#[test]
fn a_value_that_is_not_a_node_id_is_a_usage_error() {
    let id: NodeId = STRANGER_HEX.parse().expect("a valid node id");
    let short = id.fmt_short().to_string();

    for args in [
        vec!["remove", "abc123"],
        vec!["remove", short.as_str()],
        vec!["remove", &STRANGER_HEX[..10]],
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

/// `noos remove` starts its node when none is running, like `noos invite`, and says nothing about
/// that: what it says is that the node it started is in no network.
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

/// `noos --help` lists `remove` with its one line, aligned with the other commands, between `ping`
/// and `resources`.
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
