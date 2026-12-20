use std::{
    fmt,
    io::Write as _,
    time::{SystemTime, UNIX_EPOCH},
};

use noos_node::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    NoosStop,
    Sigterm,
    CtrlC,
    CtrlBreak,
    ConsoleClosing,
}

impl fmt::Display for StopReason {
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

#[must_use]
pub fn utc_time(at: SystemTime) -> String {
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

#[must_use]
pub fn started_line(at: SystemTime, version: &str) -> String {
    format!("noos: started at {}, noos {version}", utc_time(at))
}

#[must_use]
pub fn stopped_line(at: SystemTime, reason: StopReason) -> String {
    format!("noos: stopped at {} by {reason}", utc_time(at))
}

fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub(crate) fn append_started(config: &Config) {
    let line = started_line(SystemTime::now(), version());
    append(config, &line);
}

pub(crate) fn append_stopped(config: &Config, reason: StopReason) {
    let line = stopped_line(SystemTime::now(), reason);
    append(config, &line);
}

fn append(config: &Config, line: &str) {
    let Ok(mut log) = config.open_private_log() else {
        return;
    };
    let _ = writeln!(log, "{line}");
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = u32::try_from(day_of_year - (153 * shifted_month + 2) / 5 + 1).expect("a day from 1");
    let month = u32::try_from(if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    })
    .expect("a month from 1");
    (if month <= 2 { year + 1 } else { year }, month, day)
}
