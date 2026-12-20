//! `noos ping`, end to end: the one line a pong prints, and each way a ping can fail.
//!
//! The failures are told apart by who said no. A node this node does not list is refused before
//! anything is dialled; a member there is no address for cannot be dialled at all; a member that is
//! there and does not list this node back refuses it; a member that took the connection and said
//! nothing answered nothing. All four name the node the person asked about, in full, because that is
//! the ID they typed and the ID `noos net` prints.
//!
//! Three of them need a member list that disagrees with the network, which a join cannot make — a
//! join enrolls both sides — so those tests write the node's own record, the way `noos-node`'s tests
//! do, and start the node under test in this process.

use std::time::Duration;

use noos_cli::format_rtt;
use noos_node::{NetworkId, NodeId};
use predicates::prelude::*;
use predicates::str::contains;

use crate::common::{
    Inviter, LocalNode, Noos, STRANGER_HEX, SilentMember, node_running, seed_network,
    seed_network_in,
};

/// A pong line, taken apart: the short ID it names, the milliseconds it reports, and the route it
/// says the answer travelled on.
fn pong(line: &str) -> (String, String, String) {
    let (short, rest) = line.split_once(": ").unwrap_or_else(|| {
        panic!("`noos ping` should print `<id>: <time>, <route>`, got {line:?}")
    });
    let (ms, route) = rest
        .split_once(" ms, ")
        .unwrap_or_else(|| panic!("`noos ping` should print `<time> ms, <route>`, got {line:?}"));

    (short.to_owned(), ms.to_owned(), route.trim_end().to_owned())
}

/// `noos ping` on a member of this node's network prints one line: the node, the time its answer
/// took, and the link it arrived on.
///
/// The time is the node's measurement, on its connection to the member, so the line says nothing
/// about the socket between the node and this command. Local-only mode has no relay, so the route is
/// direct.
#[test]
fn a_ping_prints_the_node_its_time_and_its_route() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut run = Noos::in_dir(&dir);
    run.args(["join", &inviter.invite().to_string()])
        .assert()
        .success();

    let output = run
        .reset_args()
        .args(["ping", &inviter.id().to_string()])
        .output()
        .expect("run the noos binary");

    assert!(
        output.status.success(),
        "`noos ping` failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        output.stderr.is_empty(),
        "`noos ping` said something on stderr: {}",
        String::from_utf8_lossy(&output.stderr),
    );

    let stdout = String::from_utf8(output.stdout).expect("`noos ping` should print UTF-8");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "`noos ping` prints exactly one line: {stdout:?}"
    );

    let (short, ms, route) = pong(lines[0]);
    assert_eq!(
        short,
        inviter.id().fmt_short().to_string(),
        "the line names the node that was pinged, in its short form",
    );
    let (whole, tenths) = ms
        .split_once('.')
        .unwrap_or_else(|| panic!("the round trip has one decimal place: {ms:?}"));
    assert!(
        !whole.is_empty()
            && whole.chars().all(|c| c.is_ascii_digit())
            && tenths.len() == 1
            && tenths.chars().all(|c| c.is_ascii_digit()),
        "the round trip is milliseconds with one decimal place: {ms:?}"
    );
    assert_eq!(
        route, "direct, post-quantum",
        "local-only mode has no relay to travel on, and both nodes are on this version",
    );
    assert!(stdout.ends_with('\n'), "{stdout:?} ends without a newline");
}

/// The round trip is shown in milliseconds with one decimal place, so a link faster than a
/// millisecond (a reused connection on one machine) reads as what it was rather than `0 ms`.
#[test]
fn the_round_trip_has_one_decimal_place() {
    let cases = [
        (Duration::ZERO, "0.0 ms"),
        (Duration::from_micros(400), "0.4 ms"),
        (Duration::from_micros(40), "0.0 ms"),
        (Duration::from_millis(8), "8.0 ms"),
        (Duration::from_micros(23_460), "23.5 ms"),
        (Duration::from_secs(2), "2000.0 ms"),
    ];
    for (rtt, expected) in cases {
        assert_eq!(format_rtt(rtt), expected, "{rtt:?}");
    }
}

/// A node this node does not list is refused before anything is dialled, and the message names it in
/// full: the ID that was typed is the ID that was not found.
#[test]
fn a_node_this_node_does_not_list_is_named() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let _node = LocalNode::in_dir(&dir);

    let stranger: NodeId = STRANGER_HEX.parse().expect("a valid node id");
    let mut run = Noos::in_dir(&dir);
    run.args(["ping", &stranger.to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!(
            "noos: {stranger} is not a member of this network\n"
        ));
}

/// A member listed with no address recorded for it cannot be dialled, which is the same failure as a
/// member that is not there: nothing at that member answers.
///
/// This is what a member list looks like when whoever announced a member did not know its own
/// addresses yet. `noos-node`'s own tests dial a member whose node has stopped, which is the other
/// way to have nothing answer.
#[test]
fn a_member_with_no_address_could_not_be_reached() {
    let stranger: NodeId = STRANGER_HEX.parse().expect("a valid node id");
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network(&dir, &[iroh::EndpointAddr::new(stranger.into())]);
    let _node = LocalNode::in_dir(&dir);

    let mut run = Noos::in_dir(&dir);
    run.args(["ping", &stranger.to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!("noos: could not reach {stranger}\n"));
}

/// A member that is running, and does not list this node back, refuses the dial. Its own record was
/// seeded, because the ordinary way to be a member — a join — enrolls both ends.
#[test]
fn a_member_that_does_not_list_this_node_refused_it() {
    // A node in this network that lists nobody: it answers the member protocol by refusing it.
    // In the same network rather than in none, because a node in none answers "not in your
    // network", which the node under test takes as a leave when its start-up sync hears it
    // first, and then the ping is refused before anything is dialled.
    let network = NetworkId::generate();
    let other_dir = tempfile::tempdir().expect("temp NOOS_HOME for the other node");
    seed_network_in(&other_dir, network, &[]);
    let other = LocalNode::in_dir(&other_dir);
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network_in(&dir, network, &[other.addr()]);
    let _node = LocalNode::in_dir(&dir);

    let member = other.id();
    let mut run = Noos::in_dir(&dir);
    run.args(["ping", &member.to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!("noos: {member} refused the ping\n"));
}

/// A member that took the connection and answered nothing is not a member that is not there, and the
/// words say which: the dial happened, and nothing came of it.
#[test]
fn a_member_that_answers_nothing_did_not_answer() {
    let silent = SilentMember::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network(&dir, &[silent.addr()]);
    let _node = LocalNode::in_dir(&dir);

    let member = silent.id();
    let mut run = Noos::in_dir(&dir);
    run.args(["ping", &member.to_string()])
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!("noos: {member} did not answer\n"));
}

/// An argument that is neither a node ID nor a node's name never reaches a node: clap refuses it
/// while checking the value, which is before this command would have needed a node at all.
///
/// A short prefix of a real ID in capitals is refused with the same words as nonsense. In lowercase
/// it is a name, not a prefix: a ping is a request to one node, and a prefix names whichever nodes
/// start with those characters.
#[test]
fn a_value_that_is_not_a_node_id_is_a_usage_error() {
    let prefix = STRANGER_HEX[..10].to_uppercase();

    for args in [
        vec!["ping", "Abc123"],
        vec!["ping", "not_a_node_id"],
        vec!["ping", &prefix],
        vec!["ping", ""],
        vec!["ping", "with space"],
        vec!["ping", "nöde-ünïcödé"],
        vec!["ping", "--", "-starts-with-dash"],
        vec!["ping", "--", "--looks-like-a-flag"],
    ] {
        let mut run = Noos::new();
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
