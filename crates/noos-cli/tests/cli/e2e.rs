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
