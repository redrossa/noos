//! End-to-end: the real `noos` binary, real handlers, real stdout.
//!
//! Only the commands whose whole answer is one line live here. What `noos net` prints row by row,
//! and what `noos ping` prints when a member answers, are sets of tests of their own in `net.rs`
//! and `ping.rs`.

use predicates::prelude::*;

use crate::common::{Inviter, joined_node, noos};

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

/// What a successful leave prints: nothing at all. `leave.rs` checks the leave itself, and
/// what a node in no network is told.
#[test]
fn leave_prints_nothing() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&dir, &inviter);

    run.reset_args()
        .arg("leave")
        .assert()
        .success()
        .stdout("")
        .stderr("");
}
