//! `noos leave`, end to end: what it exits with, what it prints, and what its node and the
//! node's members hold afterwards.
//!
//! The node that leaves runs in a `NOOS_HOME` of its own: either started by `noos join`, the way
//! a person's node would be, or started inside the test ([`LocalNode`]) when the test needs a
//! limit no `noos` command can set. The other member is always a node inside the test
//! ([`Inviter`]), so the test can stop it and ask it what it lists.

use std::time::Duration;

use crate::common::{Inviter, LocalNode, Noos, joined_node, network, node_id, node_running, noos};

/// What `noos leave` says on a node that is in no network, and all it says.
const NOT_IN_A_NETWORK: &str = "noos: this node is not in a network\n";

/// How long the node in these tests waits for one member to take its leave: short, because a
/// member that is stopped never takes it, and the default would make the test wait 5 seconds
/// to show that nothing waits for it.
const ANNOUNCE_LIMIT: Duration = Duration::from_millis(300);

/// A node that leaves its network says nothing and exits 0. Afterwards it is in no network,
/// and the member it told no longer lists it.
#[test]
fn leaving_a_network_prints_nothing_and_the_member_stops_listing_this_node() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut run = joined_node(&dir, &inviter);
    let this_node = node_id(run.config());
    assert!(
        network(inviter.config()).is_member(this_node),
        "the join enrolled this node",
    );

    run.reset_args()
        .arg("leave")
        .assert()
        .success()
        .stdout("")
        .stderr("");

    run.reset_args()
        .arg("net")
        .assert()
        .success()
        .stdout("not in a network\n")
        .stderr("");

    let inviters = network(inviter.config());
    assert!(
        !inviters.is_member(this_node),
        "the inviter heard the leave: {inviters:?}",
    );
}

/// A node in no network has nothing to leave, and says so: exit 1, one line on stderr.
#[test]
fn leaving_with_no_network_says_so() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let _node = LocalNode::in_dir(&dir);

    let mut run = Noos::in_dir(&dir);
    run.arg("leave")
        .assert()
        .code(1)
        .stdout("")
        .stderr(NOT_IN_A_NETWORK);

    assert!(
        network(run.config()).network.is_none(),
        "and it is still in no network",
    );
}

/// Telling the members is best effort, so a leave that reached nobody is still a leave: exit
/// 0, nothing printed, and the node is in no network.
#[test]
fn leaving_while_every_other_member_is_stopped_still_works() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let node = LocalNode::in_dir_with(&dir, |config| config.announce_timeout = ANNOUNCE_LIMIT);

    let inviter = Inviter::spawn();
    node.join(&inviter);
    drop(inviter);

    let mut run = Noos::in_dir(&dir);
    run.arg("leave").assert().success().stdout("").stderr("");

    assert!(
        network(run.config()).network.is_none(),
        "the node left, though nobody heard",
    );
}

/// `noos leave` starts its node when none is running, like every command that changes one,
/// and says nothing about that: what it says is that the node it started is in no network.
#[test]
fn leaving_with_no_node_running_starts_one_and_says_it_is_in_no_network() {
    let mut run = noos();
    assert!(!node_running(run.config()), "no node before the command");

    run.arg("leave")
        .assert()
        .code(1)
        .stdout("")
        .stderr(NOT_IN_A_NETWORK);

    assert!(
        node_running(run.config()),
        "`noos leave` started a node, and left it running",
    );
}
