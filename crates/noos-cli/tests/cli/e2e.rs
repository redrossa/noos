//! End-to-end: the real `noos` binary, real handlers, real stdout.

use crate::common::noos;

#[test]
fn invite_prints_join_command() {
    noos().arg("invite").assert().success().stdout(
        "Run this on the node you want to invite:\n\
         \n    noos join <invite-id>\n",
    );
}

#[test]
fn join_requests_to_join_with_invite() {
    noos()
        .args(["join", "abc123"])
        .assert()
        .success()
        .stdout("Requesting to join the network with invite abc123...\n");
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
