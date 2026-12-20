use crate::common::{LocalNode, Noos, noos};

#[test]
fn status_with_no_node_is_not_running() {
    let mut run = noos();

    run.arg("status")
        .assert()
        .success()
        .stdout("not running\n")
        .stderr("");

    assert!(
        !run.config().data_dir.exists(),
        "`noos status` created {:?}",
        run.config().data_dir,
    );
}

#[test]
fn status_follows_start_and_stop() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);

    run.arg("start").assert().success();
    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("running\n")
        .stderr("");

    run.reset_args().arg("stop").assert().success();
    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("not running\n")
        .stderr("");
}

#[test]
fn a_node_in_another_process_is_running() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let _node = LocalNode::in_dir(&dir);

    Noos::in_dir(&dir)
        .arg("status")
        .assert()
        .success()
        .stdout("running\n");
}

#[cfg(unix)]
#[test]
fn a_leftover_socket_file_is_not_running() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("start").assert().success();
    run.reset_args().arg("stop").assert().success();
    let socket = run.config().socket_path.clone();
    std::fs::write(&socket, b"").expect("leave a socket file behind");

    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("not running\n");
}
