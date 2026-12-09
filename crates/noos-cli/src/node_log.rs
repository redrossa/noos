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

use std::{fmt, time::SystemTime};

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
        let _ = f;
        todo!()
    }
}

/// `at` in UTC, in whole seconds, as `YYYY-MM-DDTHH:MM:SSZ`: `2026-12-08T15:29:32Z`. A fraction
/// of a second is dropped, not rounded.
pub fn utc_time(at: SystemTime) -> String {
    let _ = at;
    todo!()
}

/// The line a node appends to its log when it has started, without its newline:
/// `noos: started at <TIME>, noos <VERSION>`, with `<TIME>` as [`utc_time`] writes `at`.
pub fn started_line(at: SystemTime, version: &str) -> String {
    let _ = (at, version);
    todo!()
}

/// The line a node appends to its log when it has shut down, without its newline:
/// `noos: stopped at <TIME> by <REASON>`, with `<TIME>` as [`utc_time`] writes `at`, and
/// `<REASON>` as [`StopReason`] displays `reason`.
pub fn stopped_line(at: SystemTime, reason: StopReason) -> String {
    let _ = (at, reason);
    todo!()
}
