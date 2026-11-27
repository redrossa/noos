//! End-to-end: the real `noos` binary, real handlers, real stdout.

use predicates::prelude::*;

use crate::common::{Inviter, noos};

#[test]
fn invite_prints_a_code() {
    noos()
        .arg("invite")
        .assert()
        .success()
        .stdout(
            predicate::str::starts_with("noos1")
                .and(predicate::str::ends_with("\n"))
                .and(predicate::str::contains("\n\n").not()),
        )
        .stderr("");
}

/// What a successful join prints: nothing at all. `join.rs` is where the join itself, and
/// every way a join can be refused, is checked.
#[test]
fn join_prints_nothing() {
    let inviter = Inviter::spawn();

    noos()
        .args(["join", &inviter.invite().to_string()])
        .assert()
        .success()
        .stdout("")
        .stderr("");
}

#[test]
fn leave_reports_leaving() {
    noos()
        .arg("leave")
        .assert()
        .success()
        .stdout("Leaving this node's network...\n");
}

#[test]
fn net_reports_no_connections() {
    noos().arg("net").assert().success().stdout(
        "Not connected to any nodes.\n\
         \nRun `noos invite` to invite another node.\n",
    );
}

#[test]
fn ping_pings_node() {
    noos()
        .args(["ping", "abc123"])
        .assert()
        .success()
        .stdout("Pinging node abc123...\n");
}
