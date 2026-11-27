//! `noos invite`: the code it prints, and the node it prints it from.
//!
//! `noos invite` answers and exits: one line on stdout, nothing on stderr. How long the
//! code stays valid, and what replaces it, is the node's business, which `noos-node`'s own
//! tests cover.

use noos_node::Invite;

use crate::common::{Noos, data_dir_is_taken, node_id, node_running};

/// Run `noos invite` and take the one code it printed as an [`Invite`].
///
/// Exiting 0, saying nothing on stderr, and printing exactly one line that parses is all
/// the command promises, so every test here checks it the same way.
fn invite_code(noos: &mut Noos) -> Invite {
    let output = noos.arg("invite").output().expect("run the noos binary");

    assert!(
        output.status.success(),
        "`noos invite` failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        output.stderr.is_empty(),
        "`noos invite` wrote to stderr: {}",
        String::from_utf8_lossy(&output.stderr),
    );

    let code = String::from_utf8(output.stdout).expect("the code is UTF-8");
    let mut lines = code.lines();
    let line = lines
        .next()
        .unwrap_or_else(|| panic!("`noos invite` printed nothing"));
    assert!(
        lines.next().is_none(),
        "`noos invite` should print only its code, got {code:?}",
    );

    line.parse().unwrap_or_else(|err| {
        panic!("`noos invite` printed {line:?}, which is not an invite: {err}")
    })
}

#[test]
fn invite_prints_one_code_and_exits() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = Noos::in_dir(&dir);

    let ticket = invite_code(&mut noos);

    // It names the node running in this data directory, which is the node to dial.
    assert_eq!(
        ticket.node_id(),
        node_id(noos.config()),
        "the code names the running node",
    );
}

#[test]
fn invite_starts_the_node_it_needs_without_saying_so() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = Noos::in_dir(&dir);

    assert!(
        !node_running(noos.config()),
        "no node should be running before `noos invite`",
    );

    let ticket = invite_code(&mut noos);

    // A node was started for it, silently: a directory exists because a daemon needed a
    // place for its state and its log, and the socket answers.
    assert!(
        noos.config().data_dir.exists(),
        "`noos invite` should create {:?}",
        noos.config().data_dir,
    );
    assert!(
        node_running(noos.config()),
        "`noos invite` left no node running",
    );
    assert_eq!(
        ticket.node_id(),
        node_id(noos.config()),
        "the code names the node it started",
    );
}

#[test]
fn two_invites_print_different_codes_against_one_node() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut first = Noos::in_dir(&dir);
    let one = invite_code(&mut first);
    let id = node_id(first.config());

    let mut second = Noos::in_dir(&dir);
    let other = invite_code(&mut second);

    assert_ne!(
        one.secret(),
        other.secret(),
        "the second invite got its own secret",
    );
    assert_ne!(
        one.to_string(),
        other.to_string(),
        "so the two codes differ too",
    );

    // And one node answered both: a daemon that cannot take the data directory exits, so
    // a directory still held by a node means exactly one node is running in it.
    assert_eq!(
        node_id(second.config()),
        id,
        "both commands talk to the same node",
    );
    assert!(
        data_dir_is_taken(first.config()),
        "one daemon should hold {:?}",
        first.config().data_dir,
    );
}

/// Two commands that both find no node may both start one, but only one daemon is left
/// running, and each command still printed its own code.
#[test]
fn two_invite_processes_started_together_leave_exactly_one_daemon() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut one = Noos::in_dir(&dir);
    let mut two = Noos::in_dir(&dir);

    let mut first = one.arg("invite").spawn();
    let mut second = two.arg("invite").spawn();

    let one_code = first.stdout_line();
    let other_code = second.stdout_line();

    let first_status = first.wait();
    let second_status = second.wait();
    assert!(
        first_status.success(),
        "first `noos invite` failed: {first_status:?}",
    );
    assert!(
        second_status.success(),
        "second `noos invite` failed: {second_status:?}",
    );

    assert_ne!(
        one_code, other_code,
        "two invites are never the same invite"
    );
    assert_eq!(first.stdout_text(), "", "each printed only its code");
    assert_eq!(second.stdout_text(), "", "each printed only its code");
    assert_eq!(first.stderr_text(), "", "and neither said anything else");
    assert_eq!(second.stderr_text(), "", "and neither said anything else");

    let config = one.config();
    let id = node_id(config);
    assert_eq!(node_id(two.config()), id, "both used the same node");
    assert!(
        data_dir_is_taken(config),
        "one node should hold {:?}",
        config.data_dir,
    );
}
