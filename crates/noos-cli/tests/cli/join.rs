use iroh::EndpointAddr;
use noos_node::Invite;
use predicates::prelude::*;
use predicates::str::contains;

use crate::common::{
    Inviter, Noos, STRANGER_HEX, listed, network, node_id, node_running, noos, test_secret,
};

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

    let mut again = Noos::in_dir(&dir);
    again
        .args(["join", &inviter.invite().to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: this node is already in a network; run noos leave first\n");

    let network = network(again.config());
    assert_eq!(listed(&network), [inviter.id()], "{network:?}");
}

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
    assert!(network.network.is_none(), "nothing was joined: {network:?}");
}

#[test]
fn a_code_answered_by_another_node_is_reported_as_unreachable() {
    let inviter = Inviter::spawn();
    let stranger: noos_node::NodeId = STRANGER_HEX.parse().expect("a valid node id");

    let mut addr = inviter.addr();
    addr.id = stranger.into();
    let code = strangers_code(addr);

    let mut run = noos();
    run.args(["join", &code])
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: could not reach the inviting node\n");

    let inviter_network = network(inviter.config());
    assert!(
        inviter_network.network.is_none(),
        "the node behind that address enrolled nobody: {inviter_network:?}",
    );
}

#[test]
fn a_code_that_is_not_a_code_costs_the_real_code_nothing() {
    let inviter = Inviter::spawn();
    let real = inviter.invite().to_string();

    let mut mistyped = noos();
    mistyped
        .args(["join", &real.replace("noos1", "noos2")])
        .assert()
        .code(2)
        .stdout("")
        .stderr(contains("invalid value"));

    let mut guess = noos();
    guess
        .args(["join", &strangers_code(inviter.addr())])
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: the invite code is invalid or expired\n");

    let mut joiner = noos();
    joiner.args(["join", &real]).assert().success();
}
