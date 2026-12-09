//! A node's log, `node.log` in its data folder, says when the node started and why it stopped:
//! `noos: started at <TIME>, noos <VERSION>` once it has started, and `noos: stopped at <TIME> by
//! <REASON>` once it has shut down, each ending with a newline. See `noos_cli::node_log`.
//!
//! A node writes its `started` line before it answers anyone, and its `stopped` line before it
//! lets go of its data folder, so each is there once `noos start` or `noos stop` returns, which
//! the tests under "Written before anyone can see the node" check. Most other tests wait for the
//! line anyway, or for a foreground node's process to exit, which a signal gives no command to
//! wait for.
//!
//! `<TIME>` is checked against the clock read just before and just after what the line records,
//! in whole seconds, so no test depends on how long a node takes.
//!
//! Signals are Unix's, so the tests that send one are too. Ctrl+C and a console closing on
//! Windows are console events, and `windows.rs` sends them.

use std::{
    fs,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use noos_cli::node_log::{StopReason, started_line, stopped_line, utc_time};
use noos_node::Config;

use crate::common::{Noos, Running, shutdown_node, wait_until};

/// The command under test, for a node in the foreground.
const FOREGROUND: [&str; 2] = ["start", "--foreground"];

/// What the tests write in a log before a node does, to see that it stays.
const EARLIER: &str = "an earlier line\n";

/// 2026-12-08T15:29:32Z, the issue's example time, in seconds since the Unix epoch.
const EXAMPLE_SECS: u64 = 1_796_743_772;

/// The time `secs` seconds and `millis` milliseconds after the Unix epoch.
fn at(secs: u64, millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_millis(millis)
}

/// The version a node names in its `started` line: what `noos --version` prints after `noos `.
pub(crate) fn version() -> String {
    let output = crate::common::noos()
        .arg("--version")
        .output()
        .expect("run noos --version");
    assert!(output.status.success(), "noos --version: {output:?}");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 version");
    stdout
        .strip_prefix("noos ")
        .and_then(|rest| rest.strip_suffix('\n'))
        .unwrap_or_else(|| panic!("noos --version printed {stdout:?}"))
        .to_owned()
}

/// The clock now, in whole seconds since the Unix epoch.
pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_secs()
}

/// What the node's log holds, or nothing when there is no log.
pub(crate) fn log(config: &Config) -> String {
    fs::read_to_string(config.log_path()).unwrap_or_default()
}

/// Wait until the node's log holds `count` whole lines, each ending with a newline, and return it.
pub(crate) fn wait_for_lines(config: &Config, count: usize) -> String {
    wait_until(&format!("{count} lines in node.log"), || {
        let text = log(config);
        text.ends_with('\n') && text.lines().count() >= count
    });
    log(config)
}

/// Seconds since the Unix epoch of `time`, which must be `YYYY-MM-DDTHH:MM:SSZ` exactly.
fn parse_time(time: &str) -> u64 {
    let bytes = time.as_bytes();
    let well_formed = bytes.len() == 20
        && bytes.iter().enumerate().all(|(i, byte)| match i {
            4 | 7 => *byte == b'-',
            10 => *byte == b'T',
            13 | 16 => *byte == b':',
            19 => *byte == b'Z',
            _ => byte.is_ascii_digit(),
        });
    assert!(well_formed, "{time:?} is not YYYY-MM-DDTHH:MM:SSZ");

    let number = |range: std::ops::Range<usize>| -> i64 { time[range].parse().expect("digits") };
    let (year, month, day) = (number(0..4), number(5..7), number(8..10));
    let (hour, minute, second) = (number(11..13), number(14..16), number(17..19));
    assert!(
        (1..=12).contains(&month)
            && (1..=31).contains(&day)
            && hour < 24
            && minute < 60
            && second < 60,
        "{time:?} is no time",
    );

    // Days from 1970-01-01 to the date, in the proleptic Gregorian calendar.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;

    u64::try_from(days * 86_400 + hour * 3_600 + minute * 60 + second).expect("after 1970")
}

/// Check that `line` is a `started` line for this `noos`, at a time from `from` to `to`.
pub(crate) fn assert_started(line: &str, from: u64, to: u64) {
    let Some((time, logged_version)) = line
        .strip_prefix("noos: started at ")
        .and_then(|rest| rest.split_once(", noos "))
    else {
        panic!("{line:?} is not `noos: started at <TIME>, noos <VERSION>`");
    };
    assert_eq!(logged_version, version(), "the version in {line:?}");
    let secs = parse_time(time);
    assert!(
        (from..=to).contains(&secs),
        "{line:?} is not between {} and {}",
        utc(from),
        utc(to),
    );
}

/// Check that `line` is a `stopped` line naming `reason`, at a time from `from` to `to`.
pub(crate) fn assert_stopped(line: &str, reason: &str, from: u64, to: u64) {
    let Some((time, logged_reason)) = line
        .strip_prefix("noos: stopped at ")
        .and_then(|rest| rest.split_once(" by "))
    else {
        panic!("{line:?} is not `noos: stopped at <TIME> by <REASON>`");
    };
    assert_eq!(logged_reason, reason, "the reason in {line:?}");
    let secs = parse_time(time);
    assert!(
        (from..=to).contains(&secs),
        "{line:?} is not between {} and {}",
        utc(from),
        utc(to),
    );
}

/// `secs` as a time to read in a failure, without the code under test.
fn utc(secs: u64) -> String {
    format!("{secs} seconds after 1970-01-01T00:00:00Z")
}

/// The lines of a log, each of which must end with a newline.
pub(crate) fn lines(log: &str) -> Vec<&str> {
    assert!(
        log.is_empty() || log.ends_with('\n'),
        "the log's last line ends with a newline: {log:?}"
    );
    log.lines().collect()
}

/// Start a node in the foreground in `dir`, whose log holds `before` lines, and wait until it has
/// written its `started` line after them.
fn foreground(dir: &tempfile::TempDir, before: usize) -> (Noos, Running) {
    let mut node = Noos::in_dir(dir);
    let running = node.args(FOREGROUND).spawn();
    node.client();
    wait_for_lines(node.config(), before + 1);
    (node, running)
}

/// Wait for a node in the foreground to exit, and check it exited 0 having printed nothing.
fn exits_quietly(running: &mut Running) {
    let status = running.wait();
    assert!(status.success(), "it should exit 0: {status:?}");
    assert_eq!(running.stdout_text(), "", "nothing on stdout");
    assert_eq!(running.stderr_text(), "", "nothing on stderr");
}

/// Write `text` as the node's log before any node has, in a data folder made as a node makes it.
fn write_log(config: &Config, text: &str) {
    config.create_data_dir().expect("create the data folder");
    fs::write(config.log_path(), text).expect("write node.log");
}

// The lines themselves.

/// The time is in UTC, in whole seconds: a fraction of a second is dropped, not rounded.
#[test]
fn a_time_is_utc_in_whole_seconds() {
    assert_eq!(utc_time(at(EXAMPLE_SECS, 0)), "2026-12-08T15:29:32Z");
    assert_eq!(utc_time(at(EXAMPLE_SECS, 999)), "2026-12-08T15:29:32Z");
    assert_eq!(utc_time(at(0, 0)), "1970-01-01T00:00:00Z");
    assert_eq!(utc_time(at(946_684_800, 0)), "2000-01-01T00:00:00Z");
    assert_eq!(utc_time(at(1_835_481_599, 500)), "2028-02-29T23:59:59Z");
    assert_eq!(utc_time(at(4_107_575_107, 0)), "2100-03-01T09:05:07Z");
}

/// The `started` line names the time and the version.
#[test]
fn the_started_line_names_the_time_and_version() {
    assert_eq!(
        started_line(at(EXAMPLE_SECS, 250), "0.1.31"),
        "noos: started at 2026-12-08T15:29:32Z, noos 0.1.31",
    );
}

/// The `stopped` line names the time and each reason in its own words.
#[test]
fn the_stopped_line_names_the_time_and_reason() {
    let cases = [
        (StopReason::NoosStop, "noos stop"),
        (StopReason::Sigterm, "SIGTERM"),
        (StopReason::CtrlC, "Ctrl+C"),
        (StopReason::CtrlBreak, "Ctrl+Break"),
        (StopReason::ConsoleClosing, "the console closing"),
    ];
    for (reason, words) in cases {
        assert_eq!(reason.to_string(), words, "{reason:?}");
        assert_eq!(
            stopped_line(at(EXAMPLE_SECS, 0), reason),
            format!("noos: stopped at 2026-12-08T15:29:32Z by {words}"),
        );
    }
}

// A node in the background.

/// A node `noos start` starts in the background appends its `started` line, and `noos start`
/// still says nothing.
#[test]
fn a_background_node_logs_that_it_started() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);

    let from = now();
    run.arg("start").assert().success().stdout("").stderr("");
    let text = wait_for_lines(run.config(), 1);
    let to = now();

    let lines = lines(&text);
    assert_eq!(lines.len(), 1, "one line: {text:?}");
    assert_started(lines[0], from, to);
}

/// `noos stop` stops a node in the background, which then appends `stopped ... by noos stop`.
#[test]
fn noos_stop_is_logged_for_a_background_node() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let from = now();
    run.arg("start").assert().success();
    wait_for_lines(run.config(), 1);

    let stopping = now();
    run.reset_args()
        .arg("stop")
        .assert()
        .success()
        .stdout("")
        .stderr("");
    let text = wait_for_lines(run.config(), 2);
    let to = now();

    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "noos stop", stopping, to);
}

/// SIGTERM sent to the process of a node in the background is logged as `SIGTERM`.
#[cfg(target_os = "linux")]
#[test]
fn sigterm_is_logged_for_a_background_node() {
    use crate::common::{node_processes, signal};

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let from = now();
    run.arg("start").assert().success();
    wait_for_lines(run.config(), 1);
    let nodes = node_processes(run.config());
    assert_eq!(nodes.len(), 1, "one node runs there: {nodes:?}");

    let stopping = now();
    signal(nodes[0].pid, "TERM");
    wait_until("the node to exit", || {
        node_processes(run.config()).is_empty()
    });
    let to = now();

    let text = log(run.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "SIGTERM", stopping, to);
}

// A node in the foreground.

/// A node in the foreground logs both lines too, in `node.log` rather than on stderr, and
/// prints nothing.
#[test]
fn noos_stop_is_logged_for_a_foreground_node() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let from = now();
    let (node, mut running) = foreground(&dir, 0);

    let stopping = now();
    Noos::in_dir(&dir)
        .arg("stop")
        .assert()
        .success()
        .stdout("")
        .stderr("");
    exits_quietly(&mut running);
    let to = now();

    let text = log(node.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "noos stop", stopping, to);
}

/// A `Shutdown` request from any client is what `noos stop` sends, so it is logged the same way.
#[test]
fn a_shutdown_request_is_logged_as_noos_stop() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let from = now();
    let (node, mut running) = foreground(&dir, 0);

    let stopping = now();
    shutdown_node(node.config()).expect("the node answers the shutdown request");
    exits_quietly(&mut running);
    let to = now();

    let text = log(node.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "noos stop", stopping, to);
}

/// SIGTERM to a node in the foreground is logged as `SIGTERM`.
#[cfg(unix)]
#[test]
fn sigterm_is_logged_for_a_foreground_node() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let from = now();
    let (node, mut running) = foreground(&dir, 0);

    let stopping = now();
    running.signal("TERM");
    exits_quietly(&mut running);
    let to = now();

    let text = log(node.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "SIGTERM", stopping, to);
}

/// SIGINT, which is what Ctrl+C sends, is logged as `Ctrl+C`.
#[cfg(unix)]
#[test]
fn sigint_is_logged_as_ctrl_c() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let from = now();
    let (node, mut running) = foreground(&dir, 0);

    let stopping = now();
    running.signal("INT");
    exits_quietly(&mut running);
    let to = now();

    let text = log(node.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "Ctrl+C", stopping, to);
}

/// SIGHUP stops no node, so it writes nothing: the only `stopped` line is the one for the
/// SIGTERM that stops it after.
#[cfg(unix)]
#[test]
fn sighup_writes_nothing() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let from = now();
    let (node, mut running) = foreground(&dir, 0);
    let id = node.client().node_id();

    running.signal("HUP");
    assert_eq!(node.client().node_id(), id, "the same node still answers");
    assert!(
        running.try_wait().is_none(),
        "SIGHUP must not stop the node"
    );

    let stopping = now();
    running.signal("TERM");
    exits_quietly(&mut running);
    let to = now();

    let text = log(node.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "SIGTERM", stopping, to);
}

/// A node killed with no chance to shut down, by SIGKILL or by Task Manager ending it, leaves its
/// `started` line with no `stopped` line after it.
#[test]
fn a_killed_node_leaves_only_its_started_line() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let from = now();
    let (node, mut running) = foreground(&dir, 0);
    let to = now();

    #[cfg(unix)]
    {
        running.signal("KILL");
        let status = running.wait();
        assert!(!status.success(), "SIGKILL ends it: {status:?}");
    }
    #[cfg(windows)]
    running.kill();

    let text = log(node.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 1, "only the started line: {text:?}");
    assert_started(lines[0], from, to);
}

// Written before anyone can see the node: the started line before it answers, and the stopped
// line before it lets go of its data folder.

/// The started line is in the log by the time `noos start` returns, which it does once the node
/// answers: no waiting for it.
#[test]
fn the_started_line_is_there_when_noos_start_returns() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);

    let from = now();
    run.arg("start").assert().success();
    let to = now();

    let text = log(run.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 1, "the started line is there: {text:?}");
    assert_started(lines[0], from, to);
}

/// A node in the foreground has written its started line by the time it first answers.
#[test]
fn a_foreground_node_has_logged_its_start_once_it_answers() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut node = Noos::in_dir(&dir);

    let from = now();
    let _running = node.args(FOREGROUND).spawn();
    node.client();
    let to = now();

    let text = log(node.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 1, "the started line is there: {text:?}");
    assert_started(lines[0], from, to);
}

/// The stopped line is in the log by the time `noos stop` returns, so restarting a node at once
/// keeps its lines in order: the old node's stopped line comes before the new one's started line.
#[test]
fn a_restart_logs_the_stop_before_the_next_start() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);

    let from = now();
    run.arg("start").assert().success();
    let stopping = now();
    run.reset_args().arg("stop").assert().success();
    let stopped = now();

    let text = log(run.config());
    let lines_after_stop = lines(&text).len();
    assert_eq!(
        lines_after_stop, 2,
        "both lines once `noos stop` returns: {text:?}"
    );

    run.reset_args().arg("start").assert().success();
    let to = now();

    let text = log(run.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 3, "three lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "noos stop", stopping, stopped);
    assert_started(lines[2], stopped, to);
}

// Only appended to.

/// The log keeps what it held, and each node that runs in the folder adds its two lines after,
/// in the background and in the foreground alike.
#[test]
fn the_log_is_only_appended_to() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    write_log(run.config(), EARLIER);

    let first = now();
    run.arg("start").assert().success();
    wait_for_lines(run.config(), 2);
    let first_stopping = now();
    run.reset_args().arg("stop").assert().success();
    wait_for_lines(run.config(), 3);
    let first_stopped = now();

    let [second, second_stopping, to] = run_and_stop(&dir, 3);

    let text = log(run.config());
    assert!(
        text.starts_with(EARLIER),
        "the earlier line stays: {text:?}"
    );
    let lines = lines(&text);
    assert_eq!(lines.len(), 5, "the earlier line and four more: {text:?}");
    assert_started(lines[1], first, first_stopping);
    assert_stopped(lines[2], "noos stop", first_stopping, first_stopped);
    assert_started(lines[3], second, second_stopping);
    assert_stopped(lines[4], "noos stop", second_stopping, to);
}

/// Run a node in the foreground in `dir`, whose log holds `before` lines, and stop it with
/// `noos stop`: the times its two lines must fall between, from its start to its stop and from
/// its stop to its exit.
fn run_and_stop(dir: &tempfile::TempDir, before: usize) -> [u64; 3] {
    let from = now();
    let (_node, mut running) = foreground(dir, before);
    let stopping = now();
    Noos::in_dir(dir).arg("stop").assert().success();
    exits_quietly(&mut running);
    [from, stopping, now()]
}

/// A failed start in the background is no node starting: after the lines of the node that ran
/// before it, the log ends with the node's error line, as before, with no `started` or `stopped`
/// line.
#[test]
fn a_failed_background_start_ends_the_log_with_its_error() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let [from, stopping, to] = run_and_stop(&dir, 0);
    fs::write(run.config().network_path(), "not a record").expect("write a broken record");

    let output = run.arg("start").output().expect("run noos start");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "noos: the node failed to start; see {}\n",
            run.config().log_path().display()
        ),
    );

    let text = log(run.config());
    let lines = lines(&text);
    assert_eq!(
        lines.len(),
        3,
        "the first node's two lines and the error line: {text:?}"
    );
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "noos stop", stopping, to);
    let error = format!(
        "noos: {} is not a network record",
        run.config().network_path().display()
    );
    assert!(
        lines[2].starts_with(&error),
        "the log ends with the error line: {text:?}",
    );
}

/// A failed start in the foreground says why on stderr alone, and leaves the log as it was: the
/// lines of the node that ran before it.
#[test]
fn a_failed_foreground_start_leaves_the_log_as_it_was() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let [from, stopping, to] = run_and_stop(&dir, 0);
    fs::write(run.config().network_path(), "not a record").expect("write a broken record");
    let before = log(run.config());

    let output = run.args(FOREGROUND).output().expect("run noos start");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "",
        "nothing on stdout"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let error = format!(
        "noos: {} is not a network record",
        run.config().network_path().display()
    );
    assert!(
        stderr.starts_with(&error) && stderr.ends_with('\n') && stderr.lines().count() == 1,
        "one error line: {stderr:?}",
    );

    let text = log(run.config());
    assert_eq!(text, before, "the log is as it was");
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "the first node's two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "noos stop", stopping, to);
}

/// A second node that finds the data folder taken is no node starting either: the log holds the
/// first node's lines alone.
#[test]
fn a_start_refused_for_a_taken_folder_writes_nothing() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let from = now();
    let (node, mut running) = foreground(&dir, 0);

    let mut second = Noos::in_dir(&dir);
    let output = second.args(FOREGROUND).output().expect("run noos start");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("already running"),
        "{output:?}",
    );

    let stopping = now();
    Noos::in_dir(&dir).arg("stop").assert().success();
    exits_quietly(&mut running);
    let to = now();

    let text = log(node.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "the first node's two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "noos stop", stopping, to);
}

// Private to the node's user.

/// The mode of the node's log, without the file type.
#[cfg(unix)]
fn log_mode(config: &Config) -> u32 {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(config.log_path())
        .expect("node.log is there")
        .permissions()
        .mode()
        & 0o777
}

/// A log a node in the background creates can be read and written by its user alone: mode
/// `0600`.
#[cfg(unix)]
#[test]
fn a_background_node_s_log_is_private() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("start").assert().success();
    wait_for_lines(run.config(), 1);

    assert_eq!(log_mode(run.config()), 0o600);
}

/// A log a node in the foreground creates is the same.
#[cfg(unix)]
#[test]
fn a_foreground_node_s_log_is_private() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let (node, _running) = foreground(&dir, 0);

    assert_eq!(log_mode(node.config()), 0o600);
}

/// A log another mode left readable by others is made `0600` once a node writes to it, as the
/// record of runs is, and keeps its lines.
#[cfg(unix)]
#[test]
fn a_log_others_could_read_is_made_private() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let run = Noos::in_dir(&dir);
    write_log(run.config(), EARLIER);
    fs::set_permissions(run.config().log_path(), fs::Permissions::from_mode(0o644))
        .expect("make node.log readable by others");

    let (node, _running) = foreground(&dir, 1);

    assert_eq!(log_mode(node.config()), 0o600);
    assert!(log(node.config()).starts_with(EARLIER), "its lines stay");
}
