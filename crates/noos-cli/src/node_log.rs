//! The lines a node appends to its log, `node.log` in its data folder, when it starts and when it
//! stops, so its owner can tell a node stopped on purpose from one that was killed.
//!
//! A node that started appends `noos: started at <TIME>, noos <VERSION>`, and one that has shut
//! down appends `noos: stopped at <TIME> by <REASON>`, each ending with a newline. A node killed
//! with no chance to shut down, by SIGKILL say, leaves its `started` line with no `stopped` line
//! after it. A start that fails, such as when another node holds the data folder, is no node
//! starting, so it writes neither line.
//!
//! `<TIME>` is the time in UTC, in whole seconds, as `YYYY-MM-DDTHH:MM:SSZ`, and `<VERSION>` is
//! what `noos --version` prints after `noos `.
//!
//! Both lines are written whether the node runs in the background or with `--foreground`, and
//! never on stderr: a node in the foreground prints nothing more there than before. The log is
//! only appended to, and only the user the node runs as may read or write it.

use std::{
    fmt,
    io::Write as _,
    time::{SystemTime, UNIX_EPOCH},
};

use noos_node::Config;

/// What stopped a node, as its `stopped` line names it.
///
/// SIGHUP stops no node, so it has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// A `Shutdown` request, which is what `noos stop` sends: `noos stop`.
    NoosStop,
    /// SIGTERM, on Linux and macOS: `SIGTERM`.
    Sigterm,
    /// Ctrl+C: SIGINT on Linux and macOS, and the console event on Windows. `Ctrl+C`.
    CtrlC,
    /// Ctrl+Break, on Windows: `Ctrl+Break`.
    CtrlBreak,
    /// The node's console closing, on Windows: `the console closing`.
    ConsoleClosing,
}

impl fmt::Display for StopReason {
    /// The reason as the `stopped` line names it, after `by `: `noos stop`, `SIGTERM`,
    /// `Ctrl+C`, `Ctrl+Break` or `the console closing`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let words = match self {
            StopReason::NoosStop => "noos stop",
            StopReason::Sigterm => "SIGTERM",
            StopReason::CtrlC => "Ctrl+C",
            StopReason::CtrlBreak => "Ctrl+Break",
            StopReason::ConsoleClosing => "the console closing",
        };
        f.write_str(words)
    }
}

/// `at` in UTC, in whole seconds, as `YYYY-MM-DDTHH:MM:SSZ`: `2026-12-08T15:29:32Z`. A fraction
/// of a second is dropped, not rounded.
#[must_use]
pub fn utc_time(at: SystemTime) -> String {
    // A clock before 1970 has no line here to write: the epoch is the closest time.
    let secs = at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let (year, month, day) = civil_from_days(i64::try_from(secs / 86_400).unwrap_or(i64::MAX));
    let second_of_day = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second_of_day / 3_600,
        second_of_day % 3_600 / 60,
        second_of_day % 60,
    )
}

/// The line a node appends to its log when it has started, without its newline:
/// `noos: started at <TIME>, noos <VERSION>`, with `<TIME>` as [`utc_time`] writes `at`.
#[must_use]
pub fn started_line(at: SystemTime, version: &str) -> String {
    format!("noos: started at {}, noos {version}", utc_time(at))
}

/// The line a node appends to its log when it has shut down, without its newline:
/// `noos: stopped at <TIME> by <REASON>`, with `<TIME>` as [`utc_time`] writes `at`, and
/// `<REASON>` as [`StopReason`] displays `reason`.
#[must_use]
pub fn stopped_line(at: SystemTime, reason: StopReason) -> String {
    format!("noos: stopped at {} by {reason}", utc_time(at))
}

/// This node's version: what `noos --version` prints after `noos `.
fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Append the `started` line for now to the log of the node in `config`.
pub(crate) fn append_started(config: &Config) {
    let line = started_line(SystemTime::now(), version());
    append(config, &line);
}

/// Append the `stopped` line for now, naming `reason`, to the log of the node in `config`.
pub(crate) fn append_stopped(config: &Config, reason: StopReason) {
    let line = stopped_line(SystemTime::now(), reason);
    append(config, &line);
}

/// Append `line` and its newline to the log in `config`'s data folder, appending only and
/// keeping the log private to the user the node runs as.
///
/// A line that cannot be written is left unwritten, and nothing is said about it: the node keeps
/// running or keeps having stopped, and a node in the foreground prints nothing on stderr, so the
/// log says what a node can and stderr stays as it was.
fn append(config: &Config, line: &str) {
    let Ok(mut log) = config.open_private_log() else {
        return;
    };
    let _ = writeln!(log, "{line}");
}

/// The civil date `days` days after 1970-01-01, as a year, month and day, in the proleptic
/// Gregorian calendar.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Days from 1970-01-01 of the era starting 1900-03-01, so each era of 400 years holds its
    // own leap days, and a year of the era runs from March to February.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    // Months run from March, the era's first, so the tenth of them, December, is the last.
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = u32::try_from(day_of_year - (153 * shifted_month + 2) / 5 + 1).expect("a day from 1");
    let month = u32::try_from(if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    })
    .expect("a month from 1");
    // January and February belong to the year after the era's year they fall in.
    (if month <= 2 { year + 1 } else { year }, month, day)
}
