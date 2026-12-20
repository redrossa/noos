//! A test whose node fails to start shows that node's log in its failure.
//!
//! A command that cannot start its node prints `noos: the node failed to start; see <PATH>`,
//! and `<PATH>` is in the test's temporary folder, which is gone by the time anyone reads the
//! failure. So the helpers in [`common`](crate::common) that run `noos` read that log as soon as
//! the command prints the line, and print it where the test harness keeps a test's output: it
//! shows with the test's failure, and not at all when the test passes.
//!
//! What a maintainer sees is the failure the harness prints, so each test here runs this test
//! binary again, on [`fixture`] alone, and reads what it printed. [`FIXTURE`] says what
//! `fixture` does there; without it, `fixture` does nothing and passes.

use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

use crate::common::{Noos, StderrFile, output_showing_node_log, show_node_log};

/// Names what [`fixture`] does when this binary runs it again, and is unset in every ordinary run.
const FIXTURE: &str = "NODE_LOG_FIXTURE";

/// What the fixture fails with, after whatever it ran.
const FIXTURE_FAILED: &str = "the fixture failed on purpose";

/// What the node's log says when its network record is not one: the node's own error.
const NODE_ERROR: &str = "network.json is not a network record";

/// The line a command prints when its node fails to start, up to the log's path.
const FAILED_TO_START: &str = "noos: the node failed to start; see ";

/// Only does something when a test here runs it again with [`FIXTURE`] set: it runs `noos` the way
/// [`FIXTURE`] names, and then fails, so the harness prints what that left in its output.
///
/// - `assert`, `output`, `spawn`: `noos invite`, whose node fails to start, run with
///   [`Noos::assert`], [`Noos::output`] or [`Noos::spawn`].
/// - `command`: the same, run directly as a std `Command`, the way the install and release tests
///   run a `noos` binary or a script that runs one, with [`output_showing_node_log`].
/// - `file`: the same, run with its stderr sent to a [`StderrFile`], which shows the log as the
///   fixture's failure drops it.
/// - `console`, on Windows: `noos start`, whose node fails to start, run in a console window of its
///   own by [`start_in_own_console`](crate::windows::start_in_own_console), while the fixture waits
///   for its node and times out.
/// - `missing`, `empty`: the line a command prints, for a log that is missing or empty.
/// - `none`: `noos start`, whose node starts.
#[test]
fn fixture() {
    let Ok(mode) = std::env::var(FIXTURE) else {
        return;
    };

    // What the command printed on stderr, which the failure repeats the way a test's own would.
    let stderr = match mode.as_str() {
        // `assert` fails here, with the message `assert_cmd` gives.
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

/// A console the `console` fixture opened, closed when dropped so it leaves no window behind.
#[cfg(windows)]
struct Closed(std::process::Child);

#[cfg(windows)]
impl Drop for Closed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A `noos` run whose node fails to start: its network record is not one, which the node says in
/// its log before it exits.
fn failing_node() -> Noos {
    let noos = Noos::new();
    let config = noos.config();
    config.create_data_dir().expect("create the data folder");
    fs::write(config.network_path(), "not a record").expect("write a broken record");
    noos
}

/// Run [`fixture`] in this test binary again, as `mode`, and return what the harness printed.
fn run_fixture(mode: &str) -> String {
    let exe = std::env::current_exe().expect("this test binary's path");
    let output: Output = Command::new(exe)
        .args(["node_log::fixture", "--exact", "--color=never"])
        .env(FIXTURE, mode)
        // The harness shows a failing test's output itself only when it captured it.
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

/// What the harness printed as the fixture's output, before its panic: what the helpers added.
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

/// Everything the harness printed as the fixture's output, its panic included: a [`StderrFile`]
/// shows the log after the panic, as the failing test unwinds.
fn whole_output(printed: &str) -> &str {
    let start = printed
        .find("---- node_log::fixture stdout ----")
        .expect("the harness shows the fixture's output");
    let section = &printed[start..];
    let end = section.find("\nfailures:").unwrap_or(section.len());
    &section[..end]
}

/// The log's path in what the harness printed, from the report that shows it.
fn reported_log(printed: &str) -> PathBuf {
    const HEADING: &str = "noos failed to start a node; its log at ";
    let start = printed.find(HEADING).expect("the report on the log") + HEADING.len();
    let rest = &printed[start..];
    let end = rest.find("node.log").expect("the log's file name") + "node.log".len();
    PathBuf::from(&rest[..end])
}

/// The log's path in what the harness printed: the path the command named first.
///
/// `assert_cmd` shows a command's stderr as a Rust string literal, which doubles the backslashes
/// in a Windows path, so they are made single again. A node's log is always `node.log`.
fn named_log(printed: &str) -> PathBuf {
    let start = printed
        .find(FAILED_TO_START)
        .expect("the command's error line")
        + FAILED_TO_START.len();
    let rest = &printed[start..];
    let end = rest.find("node.log").expect("the log's file name") + "node.log".len();
    PathBuf::from(rest[..end].replace("\\\\", "\\"))
}

/// A test that checks a command's exit code with `assert` shows the log of the node it failed to
/// start, read before the test's folder went away, after the path the command named.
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

/// A test that reads a command's output with `output` shows the log too.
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

/// A test that runs a `noos` binary directly, rather than through [`Noos`], shows the log too.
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

/// A test that runs a command in the background with `spawn` and waits for it shows the log too.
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

/// A log that is missing is said to be missing.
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

/// A log that is empty is said to be empty.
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

/// A test whose node starts prints nothing more than its own failure.
#[test]
fn a_test_with_no_node_failure_prints_nothing_more() {
    let printed = run_fixture("none");

    assert_eq!(
        shown_output(&printed).trim(),
        "",
        "nothing comes before the failure:\n{printed}",
    );
}

/// A test that sends a command's stderr to a [`StderrFile`], because it can't read it through a
/// pipe, shows the log too, as it fails.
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

/// A test that runs `noos start` in a console window of its own, and times out waiting for its
/// node, shows the log that `noos start` named in that window.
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
