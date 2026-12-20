use std::time::Duration;

use noos_cli::format_rtt;
use noos_node::{NetworkId, NodeId};
use predicates::prelude::*;
use predicates::str::contains;

use crate::common::{
    Inviter, LocalNode, Noos, STRANGER_HEX, SilentMember, node_running, seed_network,
    seed_network_in,
};

fn pong(line: &str) -> (String, String, String) {
    let (short, rest) = line.split_once(": ").unwrap_or_else(|| {
        panic!("`noos ping` should print `<id>: <time>, <route>`, got {line:?}")
    });
    let (ms, route) = rest
        .split_once(" ms, ")
        .unwrap_or_else(|| panic!("`noos ping` should print `<time> ms, <route>`, got {line:?}"));

    (short.to_owned(), ms.to_owned(), route.trim_end().to_owned())
}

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

#[test]
fn a_member_that_does_not_list_this_node_refused_it() {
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
