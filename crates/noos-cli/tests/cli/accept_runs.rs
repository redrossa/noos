//! `noos accept-runs`: which members a node lets run commands on it, kept across restarts, and
//! forgotten for a member that leaves or is removed.

use std::process::Output;

use noos_node::NodeId;

use crate::{
    common::{Inviter, Noos, OTHER_HEX, STRANGER_HEX, joined_node, node_id},
    run::{Pair, assert_run_failure},
};

/// `noos accept-runs <args>` on `run`, and its output.
fn accept_runs(run: &mut Noos, args: &[&str]) -> Output {
    run.reset_args()
        .arg("accept-runs")
        .args(args)
        .output()
        .expect("run noos accept-runs")
}

/// Expect `output` to be a success that printed `stdout` and said nothing.
fn assert_printed(output: &Output, stdout: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), stdout);
    assert!(stderr.is_empty(), "said nothing: {stderr}");
}

/// Expect `output` to be a failure, exit 1, that said exactly `error` and printed nothing.
fn assert_fails(output: &Output, error: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(stderr, format!("noos: {error}\n"));
    assert!(output.stdout.is_empty(), "printed nothing");
}

/// The allowed node IDs, as `noos accept-runs` prints them: one per line.
fn listing(nodes: &[NodeId]) -> String {
    nodes.iter().map(|node| format!("{node}\n")).collect()
}

/// A node lets no member run commands until one is added; `add` prints nothing, and from then on
/// the member is listed and may run commands.
#[test]
fn no_member_may_run_commands_until_one_is_added() {
    let mut pair = Pair::joined();
    let here = pair.here_id.to_string();

    assert_printed(&accept_runs(&mut pair.there, &[]), "");
    assert_run_failure(
        &pair.run(&["exit", "0"]),
        &format!("{} does not accept noos run from this node", pair.there_id),
    );

    assert_printed(&accept_runs(&mut pair.there, &["add", &here]), "");

    assert_printed(
        &accept_runs(&mut pair.there, &[]),
        &listing(&[pair.here_id]),
    );
    assert_eq!(pair.run(&["exit", "0"]).status.code(), Some(0));
}

/// `remove` prints nothing, and the member may no longer run commands.
#[test]
fn remove_stops_allowing_a_member() {
    let mut pair = Pair::start();
    let here = pair.here_id.to_string();

    assert_printed(&accept_runs(&mut pair.there, &["remove", &here]), "");

    assert_printed(&accept_runs(&mut pair.there, &[]), "");
    assert_run_failure(
        &pair.run(&["exit", "0"]),
        &format!("{} does not accept noos run from this node", pair.there_id),
    );
}

/// The allowed members are listed one per line, in order, each once.
#[test]
fn allowed_members_are_listed_in_order() {
    let inviter = Inviter::spawn();
    let one_dir = tempfile::tempdir().expect("a NOOS_HOME");
    let other_dir = tempfile::tempdir().expect("a NOOS_HOME");
    let mut one = joined_node(&one_dir, &inviter);
    let other = joined_node(&other_dir, &inviter);
    let other_id = node_id(other.config());
    crate::common::wait_until("the inviter's announcement to reach both", || {
        crate::common::listed(&crate::common::network(one.config())).contains(&other_id)
    });

    for node in [other_id, inviter.id(), other_id] {
        assert_printed(&accept_runs(&mut one, &["add", &node.to_string()]), "");
    }

    let mut expected = vec![other_id, inviter.id()];
    expected.sort_by_key(|node| node.to_string());
    assert_printed(&accept_runs(&mut one, &[]), &listing(&expected));
}

/// Adding a node that isn't a member fails, this node itself and a node in no network included,
/// and changes nothing.
#[test]
fn adding_a_node_that_is_not_a_member_fails() {
    let mut pair = Pair::start();
    let there = pair.there_id.to_string();

    for node in [STRANGER_HEX, &there] {
        assert_fails(
            &accept_runs(&mut pair.there, &["add", node]),
            &format!("{node} is not a member of this network"),
        );
    }
    assert_printed(
        &accept_runs(&mut pair.there, &[]),
        &listing(&[pair.here_id]),
    );

    let mut alone = Noos::new();
    assert_fails(
        &accept_runs(&mut alone, &["add", OTHER_HEX]),
        &format!("{OTHER_HEX} is not a member of this network"),
    );
    assert_printed(&accept_runs(&mut alone, &[]), "");
}

/// Removing a node that isn't allowed fails, and changes nothing.
#[test]
fn removing_a_node_that_is_not_allowed_fails() {
    let mut pair = Pair::joined();

    for node in [pair.here_id.to_string(), STRANGER_HEX.to_owned()] {
        assert_fails(
            &accept_runs(&mut pair.there, &["remove", &node]),
            &format!("{node} is not allowed to run commands on this node"),
        );
    }
    assert_printed(&accept_runs(&mut pair.there, &[]), "");
}

/// Any other arguments are a usage error, exit 2, in clap's format.
#[test]
fn other_arguments_are_a_usage_error() {
    let prefix = &STRANGER_HEX[..16];
    let cases: &[&[&str]] = &[
        &["list"],
        &[STRANGER_HEX],
        &["add"],
        &["remove"],
        &["add", prefix],
        &["add", "not-a-node"],
        &["add", STRANGER_HEX, OTHER_HEX],
        &["remove", STRANGER_HEX, "extra"],
        &["--bogus"],
    ];

    for args in cases {
        let output = accept_runs(&mut Noos::new(), args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.starts_with("error: "), "{stderr}");
        assert!(output.stdout.is_empty());
    }
}

/// The list is kept in the node's data folder, across restarts.
#[test]
fn the_list_is_kept_across_restarts() {
    let mut pair = Pair::start();

    pair.there.reset_args().arg("stop").assert().success();
    assert!(
        pair.there.config().accept_runs_path().is_file(),
        "kept in the data folder"
    );

    // Starts the node again, as `noos invite` would.
    assert_printed(
        &accept_runs(&mut pair.there, &[]),
        &listing(&[pair.here_id]),
    );
    assert_eq!(pair.run(&["exit", "0"]).status.code(), Some(0));
}

/// Wait until `there` lists no member as allowed.
fn until_none_allowed(pair: &mut Pair) {
    crate::common::wait_until("the member to be dropped", || {
        let output = accept_runs(&mut pair.there, &[]);
        output.status.success() && output.stdout.is_empty()
    });
}

/// A member that leaves the network is dropped from the list, and isn't allowed again if it joins
/// again.
#[test]
fn a_member_that_leaves_is_dropped() {
    let mut pair = Pair::start();

    pair.here.reset_args().arg("leave").assert().success();
    until_none_allowed(&mut pair);

    let output = pair
        .there
        .reset_args()
        .arg("invite")
        .output()
        .expect("run noos invite");
    let code = String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned();
    pair.here
        .reset_args()
        .args(["join", &code])
        .assert()
        .success();
    assert_printed(&accept_runs(&mut pair.there, &[]), "");
}

/// A member removed from the network is dropped from the list.
#[test]
fn a_member_that_is_removed_is_dropped() {
    let mut pair = Pair::start();

    pair.there
        .reset_args()
        .args(["remove", &pair.here_id.to_string()])
        .assert()
        .success();

    assert_printed(&accept_runs(&mut pair.there, &[]), "");
}
