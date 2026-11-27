//! `noos join`, end to end: what it exits with, what it prints, and what its node ends up
//! holding.
//!
//! The inviting node is a `noos_node::Node` running inside the test, in a data directory of
//! its own ([`Inviter`]), so these tests do not depend on `noos invite` being right before
//! they check `noos join`. The joining node is always the real binary in a `NOOS_HOME` of
//! its own, which is what makes the exit code and the exact words on stderr the thing under
//! test.
//!
//! The failures are separated by where they happen: a value that is not a code at all is
//! refused by clap before any command runs, and every other failure is the node's own
//! answer, in words a person can act on.

use iroh::EndpointAddr;
use noos_node::Invite;
use predicates::prelude::*;
use predicates::str::contains;

use crate::common::{
    Inviter, Noos, STRANGER_HEX, listed, network, node_id, node_running, noos, test_secret,
};

/// A well-formed code for `addr`, presented with a secret no node in these tests issued.
fn strangers_code(addr: EndpointAddr) -> String {
    Invite::new(addr, test_secret()).to_string()
}

#[test]
fn a_valid_code_joins_and_prints_nothing() {
    let inviter = Inviter::spawn();
    let code = inviter.invite().to_string();

    let mut joiner = noos();
    joiner
        .args(["join", &code])
        .assert()
        .success()
        .stdout("")
        .stderr("");

    // The join is in the node, not in what the command said. Each node lists the other,
    // neither lists itself, and nobody was told about a member that does not exist.
    let joiner_config = joiner.config();
    let joiner_id = node_id(joiner_config);
    let joiner_network = network(joiner_config);
    let inviter_network = network(inviter.config());

    assert_eq!(
        joiner_network.network, inviter_network.network,
        "both nodes are in the network the inviter started",
    );
    assert!(
        joiner_network.network.is_some(),
        "the joiner joined something: {joiner_network:?}",
    );
    assert!(
        inviter_network.is_member(joiner_id),
        "the inviter lists the node it invited: {inviter_network:?}",
    );
    assert!(
        joiner_network.is_member(inviter.id()),
        "the joiner lists the node it dialled: {joiner_network:?}",
    );
    assert_eq!(listed(&joiner_network), [inviter.id()], "and nobody else");
    assert_eq!(listed(&inviter_network), [joiner_id], "and nobody else");
}

/// A code enrolls one node: the second node to present the same one is refused, in the same
/// words as a code that was never issued.
/// One code, two nodes: the first joins and the second is refused in the same words as a
/// code that was never issued.
///
/// Two `NOOS_HOME`s, because two commands against one node would end up blaming that node
/// for being in a network already rather than the code for being spent.
#[test]
fn a_code_enrolls_exactly_one_node() {
    let inviter = Inviter::spawn();
    let code = inviter.invite().to_string();

    let mut first = noos();
    first.args(["join", &code]).assert().success();

    let mut second = noos();
    second
        .args(["join", &code])
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: the invite code is invalid or expired\n");

    // The first join still stands, and the refusal added nothing to it.
    let first_network = network(first.config());
    assert_eq!(listed(&first_network), [inviter.id()], "{first_network:?}");
    let joiner_id = node_id(first.config());
    assert_eq!(
        listed(&network(inviter.config())),
        [joiner_id],
        "the inviter lists exactly one joiner",
    );
    assert!(
        network(second.config()).network.is_none(),
        "the second node joined nothing",
    );
}

#[test]
fn a_node_already_in_a_network_is_told_to_leave_first() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut joined = Noos::in_dir(&dir);
    joined
        .args(["join", &inviter.invite().to_string()])
        .assert()
        .success();

    // A fresh code, so this is not the single-use rule speaking: the node refuses itself,
    // before dialling anyone.
    let mut again = Noos::in_dir(&dir);
    again
        .args(["join", &inviter.invite().to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: this node is already in a network; run noos leave first\n");

    // Which is why the network still has exactly the member it had: a local refusal sends
    // nothing and learns nothing.
    let network = network(again.config());
    assert_eq!(listed(&network), [inviter.id()], "{network:?}");
}

/// Values clap refuses: exit 2, clap's own complaint, and no node started, because parsing
/// ends before any command runs.
#[test]
fn a_code_that_is_not_a_code_is_a_usage_error() {
    for args in [
        vec!["join", "abc123"],
        vec!["join", "noos1notlongenough"],
        vec!["join", "with space"],
        vec!["join", "nöde-ünïcödé"],
        vec!["join", "--", "-starts-with-dash"],
        vec!["join", "--", "--looks-like-a-flag"],
    ] {
        let mut run = noos();
        run.args(&args)
            .assert()
            .code(2)
            .stdout("")
            .stderr(contains("error:").and(contains("invalid value")))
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

/// A well-formed code for the right node with a secret that node never issued.
///
/// The words are the same as for a spent or an expired code: a node answers a wrong guess
/// the way it answers an old one, so trying codes cannot find out how close one came.
#[test]
fn a_secret_the_inviter_never_issued_is_refused() {
    let inviter = Inviter::spawn();
    let code = strangers_code(inviter.addr());

    let mut run = noos();
    run.args(["join", &code])
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: the invite code is invalid or expired\n");

    for config in [run.config(), inviter.config()] {
        let network = network(config);
        assert!(
            network.network.is_none() && network.members.is_empty(),
            "a refusal enrolls nobody, on either side: {network:?}",
        );
    }
}

/// A code whose inviter has no address at all: there is nothing to dial.
///
/// This is what a code printed before a node knew where it was reachable gives you.
#[test]
fn a_code_with_nothing_to_dial_is_reported_as_unreachable() {
    let stranger: noos_node::NodeId = STRANGER_HEX.parse().expect("a valid node id");
    let code = strangers_code(EndpointAddr::new(stranger.into()));

    let mut run = noos();
    run.args(["join", &code])
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: could not reach the inviting node\n");

    let network = network(run.config());
    assert!(network.network.is_none(), "nothing was joined: {network:?}",);
}

/// A code whose address answers and whose node ID does not: whoever is behind that address
/// is not the node the code names, so nobody is enrolled.
#[test]
fn a_code_answered_by_another_node_is_reported_as_unreachable() {
    let inviter = Inviter::spawn();
    let stranger: noos_node::NodeId = STRANGER_HEX.parse().expect("a valid node id");

    // The live node's own addresses, under a node ID that is not its own.
    let mut addr = inviter.addr();
    addr.id = stranger.into();
    let code = strangers_code(addr);

    let mut run = noos();
    run.args(["join", &code])
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: could not reach the inviting node\n");

    // The node that was dialled joined nothing: the ID is checked before a code is spent.
    let inviter_network = network(inviter.config());
    assert!(
        inviter_network.network.is_none(),
        "the node behind that address enrolled nobody: {inviter_network:?}",
    );
}

/// A code that is not a code does not spend the real one: clap's refusal and a stranger's
/// guess both leave the inviter's own code valid.
#[test]
fn a_code_that_is_not_a_code_costs_the_real_code_nothing() {
    let inviter = Inviter::spawn();
    let real = inviter.invite().to_string();

    // The real code with its kind prefix changed: same bytes, wrong kind, so clap refuses
    // it before the node is ever asked.
    let mut mistyped = noos();
    mistyped
        .args(["join", &real.replace("noos1", "noos2")])
        .assert()
        .code(2)
        .stdout("")
        .stderr(contains("invalid value"));

    // A guess at the right node, with a secret nobody was given.
    let mut guess = noos();
    guess
        .args(["join", &strangers_code(inviter.addr())])
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: the invite code is invalid or expired\n");

    // The real code is still in the inviter's slot, so it still joins.
    let mut joiner = noos();
    joiner.args(["join", &real]).assert().success();
}
