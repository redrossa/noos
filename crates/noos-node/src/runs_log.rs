use std::{
    fs::File,
    io::{self, Write},
    path::PathBuf,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use rand::Rng;

use crate::{NodeId, fs};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunId([u8; 8]);

impl RunId {
    pub(crate) fn generate() -> Self {
        let mut bytes = [0; 8];
        rand::rng().fill_bytes(&mut bytes);
        RunId(bytes)
    }

    pub(crate) fn from_bytes(bytes: [u8; 8]) -> Self {
        RunId(bytes)
    }

    pub(crate) fn to_bytes(self) -> [u8; 8] {
        self.0
    }
}

impl std::fmt::Display for RunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct RunsLog {
    path: PathBuf,
    writing: Mutex<()>,
}

impl RunsLog {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            writing: Mutex::new(()),
        }
    }

    pub(crate) fn refused(&self, node: NodeId, command: &[Vec<u8>]) -> io::Result<()> {
        self.append(&format!("{node} refused {}", command_json(command)))
    }

    pub(crate) fn open_for_start(&self) -> io::Result<StartLine<'_>> {
        Ok(StartLine {
            log: self,
            file: self.open()?,
        })
    }

    pub(crate) fn ended(&self, node: NodeId, run: RunId, code: i32) -> io::Result<()> {
        self.append(&format!("{node} ended {run} {code}"))
    }

    fn append(&self, what: &str) -> io::Result<()> {
        let file = self.open()?;
        self.write_line(file, what)
    }

    fn open(&self) -> io::Result<File> {
        fs::open_private_append(&self.path).map_err(|err| match err {
            crate::Error::Io(err) => err,
            err => io::Error::other(err),
        })
    }

    fn write_line(&self, mut file: File, what: &str) -> io::Result<()> {
        let line = format!("{} {what}\n", rfc3339(SystemTime::now()));
        let _writing = self.writing.lock().expect("runs.log lock");
        file.write_all(line.as_bytes())?;
        file.flush()
    }
}

pub(crate) struct StartLine<'a> {
    log: &'a RunsLog,
    file: File,
}

impl StartLine<'_> {
    pub(crate) fn started(self, node: NodeId, run: RunId, command: &[Vec<u8>]) -> io::Result<()> {
        let what = format!("{node} started {run} {}", command_json(command));
        self.log.write_line(self.file, &what)
    }
}

pub(crate) fn command_json(command: &[Vec<u8>]) -> String {
    let words: Vec<String> = command
        .iter()
        .map(|word| String::from_utf8_lossy(word).into_owned())
        .collect();
    serde_json::to_string(&words).expect("strings encode as JSON")
}

pub(crate) fn rfc3339(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs().cast_signed());
    let (days, of_day) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);

    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
    )
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let of_era = z - era * 146_097;
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let day_of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn at(seconds: u64) -> String {
        rfc3339(UNIX_EPOCH + Duration::from_secs(seconds))
    }

    #[test]
    fn times_are_rfc3339_in_utc_with_whole_seconds() {
        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(at(1_796_487_069), "2026-12-05T16:11:09Z");
        assert_eq!(at(4_107_542_399), "2100-02-28T23:59:59Z");
        assert_eq!(
            rfc3339(UNIX_EPOCH + Duration::from_millis(1_500)),
            "1970-01-01T00:00:01Z"
        );
    }

    #[test]
    fn a_command_is_a_json_array_with_bytes_that_are_not_utf8_replaced() {
        let command = vec![
            b"ls".to_vec(),
            b"two \"words\"".to_vec(),
            vec![b'f', 0xff, b'o'],
            Vec::new(),
        ];

        assert_eq!(
            command_json(&command),
            r#"["ls","two \"words\"","f\ufffdo",""]"#.replace(r"\ufffd", "\u{fffd}")
        );
    }

    #[test]
    fn a_run_id_is_16_lowercase_hex_characters() {
        let id = RunId::generate().to_string();

        assert_eq!(id.len(), 16);
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(id, RunId::generate().to_string());
    }
}
