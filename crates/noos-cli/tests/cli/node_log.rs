use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

use crate::common::{Noos, StderrFile, output_showing_node_log, show_node_log};

const FIXTURE: &str = "NODE_LOG_FIXTURE";

const FIXTURE_FAILED: &str = "the fixture failed on purpose";

const NODE_ERROR: &str = "network.json is not a network record";

const FAILED_TO_START: &str = "noos: the node failed to start; see ";

#[test]
fn fixture() {
    let Ok(mode) = std::env::var(FIXTURE) else {
        return;
    };

    let stderr = match mode.as_str() {
        "assert" => {
            failing_node().arg("invite").assert().success();
            String::new()
        }
        "output" => {
            let output = failing_node().arg("invite").output().expect("run noos");
            String::from_utf8_lossy(&output.stderr).into_owned()
        }
        "command" => {
            let mut node = failing_node();
            node.arg("invite");
            let output =
                output_showing_node_log(&mut node.std_command()).expect("run noos directly");
            String::from_utf8_lossy(&output.stderr).into_owned()
        }
        "spawn" => {
            let mut node = failing_node();
            let mut running = node.arg("invite").spawn();
            running.wait();
            running.stderr_text()
        }
        "file" => {
            let mut node = failing_node();
            let stderr = StderrFile::new();
            node.arg("invite")
                .std_command()
                .stderr(stderr.stdio())
                .status()
                .expect("run noos");
            panic!("{FIXTURE_FAILED}");
        }
        #[cfg(windows)]
        "console" => {
            let node = failing_node();
            let stderr = StderrFile::new();
            let _console = Closed(crate::windows::start_in_own_console(&node, &stderr));
            crate::common::wait_until("the node `noos start` started", || {
                crate::common::node_running(node.config())
            });
            panic!("{FIXTURE_FAILED}: its node started");
        }
        "missing" | "empty" => {
            let dir = tempfile::tempdir().expect("a temp folder");
            let log = dir.path().join("node.log");
            if mode == "empty" {
                fs::write(&log, "").expect("write an empty log");
            }
            let stderr = format!("{FAILED_TO_START}{}\n", log.display());
            show_node_log(stderr.as_bytes());
            stderr
        }
        "none" => {
            Noos::new().arg("start").assert().success();
            String::new()
        }
        mode => {
            panic!(
                "{FIXTURE} is '{mode}'; it takes assert, output, command, spawn, file, console, missing, empty or none"
            )
        }
    };

    panic!("{FIXTURE_FAILED}: {stderr}");
}

#[cfg(windows)]
struct Closed(std::process::Child);

#[cfg(windows)]
impl Drop for Closed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn failing_node() -> Noos {
    let noos = Noos::new();
    let config = noos.config();
    config.create_data_dir().expect("create the data folder");
    fs::write(config.network_path(), "not a record").expect("write a broken record");
    noos
}

fn run_fixture(mode: &str) -> String {
    let exe = std::env::current_exe().expect("this test binary's path");
    let output: Output = Command::new(exe)
        .args(["node_log::fixture", "--exact", "--color=never"])
        .env(FIXTURE, mode)
        .env_remove("RUST_TEST_NOCAPTURE")
        .output()
        .expect("run this test binary again");

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        !output.status.success() && stdout.contains("panicked"),
        "the fixture should fail on purpose:\n{stdout}{}",
        String::from_utf8_lossy(&output.stderr),
    );
    stdout
}

fn shown_output(printed: &str) -> &str {
    let start = printed
        .find("---- node_log::fixture stdout ----")
        .expect("the harness shows the fixture's output");
    let section = &printed[start..];
    let section = &section[section.find('\n').map_or(0, |end| end + 1)..];
    let end = section
        .find("thread 'node_log::fixture'")
        .expect("the fixture's panic");
    &section[..end]
}

fn whole_output(printed: &str) -> &str {
    let start = printed
        .find("---- node_log::fixture stdout ----")
        .expect("the harness shows the fixture's output");
    let section = &printed[start..];
    let end = section.find("\nfailures:").unwrap_or(section.len());
    &section[..end]
}

fn reported_log(printed: &str) -> PathBuf {
    const HEADING: &str = "noos failed to start a node; its log at ";
    let start = printed.find(HEADING).expect("the report on the log") + HEADING.len();
    let rest = &printed[start..];
    let end = rest.find("node.log").expect("the log's file name") + "node.log".len();
    PathBuf::from(&rest[..end])
}

fn named_log(printed: &str) -> PathBuf {
    let start = printed
        .find(FAILED_TO_START)
        .expect("the command's error line")
        + FAILED_TO_START.len();
    let rest = &printed[start..];
    let end = rest.find("node.log").expect("the log's file name") + "node.log".len();
    PathBuf::from(rest[..end].replace("\\\\", "\\"))
}

#[test]
fn an_assert_shows_the_log_of_a_node_that_failed_to_start() {
    let printed = run_fixture("assert");
    let shown = shown_output(&printed);

    let log = named_log(&printed);
    assert!(
        shown.contains(&format!(
            "noos failed to start a node; its log at {} reads:\n",
            log.display()
        )),
        "the failure names the log:\n{printed}",
    );
    assert!(
        shown.contains(NODE_ERROR),
        "the failure shows the log's contents:\n{printed}",
    );
    assert!(!log.exists(), "the test's folder is gone, log and all");
}

#[test]
fn an_output_shows_the_log_of_a_node_that_failed_to_start() {
    let printed = run_fixture("output");
    let shown = shown_output(&printed);

    let log = named_log(&printed);
    assert!(
        shown.contains(&format!(
            "noos failed to start a node; its log at {} reads:\n",
            log.display()
        )),
        "the failure names the log:\n{printed}",
    );
    assert!(
        shown.contains(NODE_ERROR),
        "the failure shows the log's contents:\n{printed}",
    );
}

#[test]
fn a_direct_command_shows_the_log_of_a_node_that_failed_to_start() {
    let printed = run_fixture("command");
    let shown = shown_output(&printed);

    let log = named_log(&printed);
    assert!(
        shown.contains(&format!(
            "noos failed to start a node; its log at {} reads:\n",
            log.display()
        )),
        "the failure names the log:\n{printed}",
    );
    assert!(
        shown.contains(NODE_ERROR),
        "the failure shows the log's contents:\n{printed}",
    );
}

#[test]
fn a_spawn_shows_the_log_of_a_node_that_failed_to_start() {
    let printed = run_fixture("spawn");
    let shown = shown_output(&printed);

    let log = named_log(&printed);
    assert!(
        shown.contains(&format!(
            "noos failed to start a node; its log at {} reads:\n",
            log.display()
        )),
        "the failure names the log:\n{printed}",
    );
    assert!(
        shown.contains(NODE_ERROR),
        "the failure shows the log's contents:\n{printed}",
    );
}

#[test]
fn a_missing_log_is_said_to_be_missing() {
    let printed = run_fixture("missing");
    let shown = shown_output(&printed);

    let log = named_log(&printed);
    assert_eq!(
        shown.trim(),
        format!(
            "noos failed to start a node; its log at {} is missing",
            log.display()
        ),
        "the failure says the log is missing:\n{printed}",
    );
}

#[test]
fn an_empty_log_is_said_to_be_empty() {
    let printed = run_fixture("empty");
    let shown = shown_output(&printed);

    let log = named_log(&printed);
    assert_eq!(
        shown.trim(),
        format!(
            "noos failed to start a node; its log at {} is empty",
            log.display()
        ),
        "the failure says the log is empty:\n{printed}",
    );
}

#[test]
fn a_test_with_no_node_failure_prints_nothing_more() {
    let printed = run_fixture("none");

    assert_eq!(
        shown_output(&printed).trim(),
        "",
        "nothing comes before the failure:\n{printed}",
    );
}

#[test]
fn a_stderr_file_shows_the_log_of_a_node_that_failed_to_start() {
    let printed = run_fixture("file");
    let shown = whole_output(&printed);

    let log = reported_log(shown);
    assert!(
        shown.contains(&format!(
            "noos failed to start a node; its log at {} reads:\n",
            log.display()
        )),
        "the failure names the log:\n{printed}",
    );
    assert!(
        shown.contains(NODE_ERROR),
        "the failure shows the log's contents:\n{printed}",
    );
    assert!(!log.exists(), "the test's folder is gone, log and all");
}

#[cfg(windows)]
#[test]
fn a_console_s_noos_start_shows_the_log_of_a_node_that_failed_to_start() {
    let printed = run_fixture("console");
    let shown = whole_output(&printed);

    assert!(
        shown.contains("timed out waiting for the node `noos start` started"),
        "the fixture timed out waiting:\n{printed}",
    );
    let log = reported_log(shown);
    assert!(
        shown.contains(&format!(
            "noos failed to start a node; its log at {} reads:\n",
            log.display()
        )),
        "the failure names the log:\n{printed}",
    );
    assert!(
        shown.contains(NODE_ERROR),
        "the failure shows the log's contents:\n{printed}",
    );
}
