use std::{
    fs,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use noos_cli::node_log::{StopReason, started_line, stopped_line, utc_time};
use noos_node::Config;

use crate::common::{Noos, Running, shutdown_node, wait_until};

const FOREGROUND: [&str; 2] = ["start", "--foreground"];

const EARLIER: &str = "an earlier line\n";

const EXAMPLE_SECS: u64 = 1_796_743_772;

fn at(secs: u64, millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_millis(millis)
}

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

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_secs()
}

pub(crate) fn log(config: &Config) -> String {
    fs::read_to_string(config.log_path()).unwrap_or_default()
}

pub(crate) fn wait_for_lines(config: &Config, count: usize) -> String {
    wait_until(&format!("{count} lines in node.log"), || {
        let text = log(config);
        text.ends_with('\n') && text.lines().count() >= count
    });
    log(config)
}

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

    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;

    u64::try_from(days * 86_400 + hour * 3_600 + minute * 60 + second).expect("after 1970")
}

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

fn utc(secs: u64) -> String {
    format!("{secs} seconds after 1970-01-01T00:00:00Z")
}

pub(crate) fn assert_started_and_stopped(
    text: &str,
    from: u64,
    stopping: u64,
    reason: &str,
    to: u64,
) {
    let lines = lines(text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], reason, stopping, to);
}

fn assert_only_started(text: &str, from: u64, to: u64) {
    let lines = lines(text);
    assert_eq!(lines.len(), 1, "only the started line: {text:?}");
    assert_started(lines[0], from, to);
}

pub(crate) fn lines(log: &str) -> Vec<&str> {
    assert!(
        log.is_empty() || log.ends_with('\n'),
        "the log's last line ends with a newline: {log:?}"
    );
    log.lines().collect()
}

fn foreground(dir: &tempfile::TempDir, before: usize) -> (Noos, Running) {
    let mut node = Noos::in_dir(dir);
    let running = node.args(FOREGROUND).spawn();
    node.client();
    wait_for_lines(node.config(), before + 1);
    (node, running)
}

fn home() -> (tempfile::TempDir, Noos) {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let run = Noos::in_dir(&dir);
    (dir, run)
}

fn broken_after_a_run() -> (tempfile::TempDir, Noos, [u64; 3]) {
    let (dir, run) = home();
    let times = run_and_stop(&dir, 0);
    fs::write(run.config().network_path(), "not a record").expect("write a broken record");
    (dir, run, times)
}

fn foreground_node() -> (tempfile::TempDir, u64, Noos, Running) {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let from = now();
    let (node, running) = foreground(&dir, 0);
    (dir, from, node, running)
}

fn assert_stop_logged(
    node: &Noos,
    from: u64,
    running: &mut Running,
    reason: &str,
    stop: impl FnOnce(&mut Running),
) {
    let stopping = now();
    stop(running);
    exits_quietly(running);
    let to = now();

    assert_started_and_stopped(&log(node.config()), from, stopping, reason, to);
}

fn background_node() -> (tempfile::TempDir, Noos, u64) {
    let (dir, mut run) = home();
    let from = now();
    run.arg("start").assert().success();
    wait_for_lines(run.config(), 1);
    (dir, run, from)
}

fn exits_quietly(running: &mut Running) {
    let status = running.wait();
    assert!(status.success(), "it should exit 0: {status:?}");
    assert_eq!(running.stdout_text(), "", "nothing on stdout");
    assert_eq!(running.stderr_text(), "", "nothing on stderr");
}

fn write_log(config: &Config, text: &str) {
    config.create_data_dir().expect("create the data folder");
    fs::write(config.log_path(), text).expect("write node.log");
}

#[test]
fn a_time_is_utc_in_whole_seconds() {
    assert_eq!(utc_time(at(EXAMPLE_SECS, 0)), "2026-12-08T15:29:32Z");
    assert_eq!(utc_time(at(EXAMPLE_SECS, 999)), "2026-12-08T15:29:32Z");
    assert_eq!(utc_time(at(0, 0)), "1970-01-01T00:00:00Z");
    assert_eq!(utc_time(at(946_684_800, 0)), "2000-01-01T00:00:00Z");
    assert_eq!(utc_time(at(1_835_481_599, 500)), "2028-02-29T23:59:59Z");
    assert_eq!(utc_time(at(4_107_575_107, 0)), "2100-03-01T09:05:07Z");
}

#[test]
fn the_started_line_names_the_time_and_version() {
    assert_eq!(
        started_line(at(EXAMPLE_SECS, 250), "0.1.31"),
        "noos: started at 2026-12-08T15:29:32Z, noos 0.1.31",
    );
}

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

#[test]
fn a_background_node_logs_that_it_started() {
    let (_dir, mut run) = home();

    let from = now();
    run.arg("start").assert().success().stdout("").stderr("");
    let text = wait_for_lines(run.config(), 1);
    let to = now();

    assert_only_started(&text, from, to);
}

#[test]
fn noos_stop_is_logged_for_a_background_node() {
    let (_dir, mut run, from) = background_node();

    let stopping = now();
    run.reset_args()
        .arg("stop")
        .assert()
        .success()
        .stdout("")
        .stderr("");
    let text = wait_for_lines(run.config(), 2);
    let to = now();

    assert_started_and_stopped(&text, from, stopping, "noos stop", to);
}

#[cfg(target_os = "linux")]
#[test]
fn sigterm_is_logged_for_a_background_node() {
    use crate::common::{node_processes, signal};

    let (_dir, run, from) = background_node();
    let nodes = node_processes(run.config());
    assert_eq!(nodes.len(), 1, "one node runs there: {nodes:?}");

    let stopping = now();
    signal(nodes[0].pid, "TERM");
    wait_until("the node to exit", || {
        node_processes(run.config()).is_empty()
    });
    let to = now();

    assert_started_and_stopped(&log(run.config()), from, stopping, "SIGTERM", to);
}

#[test]
fn noos_stop_is_logged_for_a_foreground_node() {
    let (dir, from, node, mut running) = foreground_node();

    assert_stop_logged(&node, from, &mut running, "noos stop", |_| {
        Noos::in_dir(&dir)
            .arg("stop")
            .assert()
            .success()
            .stdout("")
            .stderr("");
    });
}

#[test]
fn a_shutdown_request_is_logged_as_noos_stop() {
    let (_dir, from, node, mut running) = foreground_node();

    assert_stop_logged(&node, from, &mut running, "noos stop", |_| {
        shutdown_node(node.config()).expect("the node answers the shutdown request");
    });
}

#[cfg(unix)]
#[test]
fn sigterm_is_logged_for_a_foreground_node() {
    let (_dir, from, node, mut running) = foreground_node();

    assert_stop_logged(&node, from, &mut running, "SIGTERM", |running| {
        running.signal("TERM");
    });
}

#[cfg(unix)]
#[test]
fn sigint_is_logged_as_ctrl_c() {
    let (_dir, from, node, mut running) = foreground_node();

    assert_stop_logged(&node, from, &mut running, "Ctrl+C", |running| {
        running.signal("INT");
    });
}

#[cfg(unix)]
#[test]
fn sighup_writes_nothing() {
    let (_dir, from, node, mut running) = foreground_node();
    let id = node.client().node_id();

    running.signal("HUP");
    assert_eq!(node.client().node_id(), id, "the same node still answers");
    assert!(
        running.try_wait().is_none(),
        "SIGHUP must not stop the node"
    );

    assert_stop_logged(&node, from, &mut running, "SIGTERM", |running| {
        running.signal("TERM");
    });
}

#[test]
fn a_killed_node_leaves_only_its_started_line() {
    let (_dir, from, node, mut running) = foreground_node();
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
    assert_only_started(&text, from, to);
}

#[test]
fn the_started_line_is_there_when_noos_start_returns() {
    let (_dir, mut run) = home();

    let from = now();
    run.arg("start").assert().success();
    let to = now();

    let text = log(run.config());
    assert_only_started(&text, from, to);
}

#[test]
fn a_foreground_node_has_logged_its_start_once_it_answers() {
    let (_dir, mut node) = home();

    let from = now();
    let _running = node.args(FOREGROUND).spawn();
    node.client();
    let to = now();

    let text = log(node.config());
    assert_only_started(&text, from, to);
}

#[test]
fn a_restart_logs_the_stop_before_the_next_start() {
    let (_dir, mut run) = home();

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

#[test]
fn the_log_is_only_appended_to() {
    let (dir, mut run) = home();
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

fn run_and_stop(dir: &tempfile::TempDir, before: usize) -> [u64; 3] {
    let from = now();
    let (_node, mut running) = foreground(dir, before);
    let stopping = now();
    Noos::in_dir(dir).arg("stop").assert().success();
    exits_quietly(&mut running);
    [from, stopping, now()]
}

#[test]
fn a_failed_background_start_ends_the_log_with_its_error() {
    let (_dir, mut run, [from, stopping, to]) = broken_after_a_run();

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

#[test]
fn a_failed_foreground_start_leaves_the_log_as_it_was() {
    let (_dir, mut run, [from, stopping, to]) = broken_after_a_run();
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
    assert_started_and_stopped(&text, from, stopping, "noos stop", to);
}

#[test]
fn a_start_refused_for_a_taken_folder_writes_nothing() {
    let (dir, from, node, mut running) = foreground_node();

    let mut second = Noos::in_dir(&dir);
    let output = second.args(FOREGROUND).output().expect("run noos start");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("already running"),
        "{output:?}",
    );

    assert_stop_logged(&node, from, &mut running, "noos stop", |_| {
        Noos::in_dir(&dir).arg("stop").assert().success();
    });
}

#[cfg(unix)]
fn log_mode(config: &Config) -> u32 {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(config.log_path())
        .expect("node.log is there")
        .permissions()
        .mode()
        & 0o777
}

#[cfg(unix)]
#[test]
fn a_background_node_s_log_is_private() {
    let (_dir, mut run) = home();
    run.arg("start").assert().success();
    wait_for_lines(run.config(), 1);

    assert_eq!(log_mode(run.config()), 0o600);
}

#[cfg(unix)]
#[test]
fn a_foreground_node_s_log_is_private() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let (node, _running) = foreground(&dir, 0);

    assert_eq!(log_mode(node.config()), 0o600);
}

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
