//! Windows: starting a program with a basic user's rights, in the caller's own console.
//!
//! A node started from an administrator shell would run with administrator rights, and so would
//! the commands members run on it. Windows can't take rights away from a running process, so a
//! node that has them starts itself again with fewer. `runas /trustlevel:0x20000` can't do that
//! for a node in the foreground: it always opens a new console and never returns the program's
//! exit code. This makes the same token `runas` does, a basic user's, and starts the program
//! with it in this console, with this process's environment, working directory and standard
//! handles. Console events such as Ctrl+C reach both, as they reach every process in a console.

use std::{ffi::OsStr, io, path::Path};

/// A program started by [`spawn`], which this process may wait for.
pub struct BasicUserChild {
    _private: (),
}

impl BasicUserChild {
    /// Its process ID.
    pub fn id(&self) -> u32 {
        unimplemented!()
    }

    /// Wait for it to end, and give its exit code.
    pub fn wait(&mut self) -> io::Result<u32> {
        unimplemented!()
    }
}

/// Start `program` with `args`, with a basic user's rights: the Administrators group only
/// denies, administrator privileges are gone, and the integrity level is medium.
pub fn spawn(program: &Path, args: &[&OsStr]) -> io::Result<BasicUserChild> {
    let _ = (program, args);
    Err(io::Error::other("not yet"))
}

/// The command line Windows passes `program` with `args`, quoted so that a program parsing it
/// the usual way, as the C runtime and Rust's std do, gets each argument back as given.
pub fn command_line(program: &Path, args: &[&OsStr]) -> Vec<u16> {
    let _ = (program, args);
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: Vec<u16>) -> String {
        String::from_utf16(&line)
            .unwrap()
            .trim_end_matches('\0')
            .to_string()
    }

    #[test]
    fn arguments_are_quoted_so_they_come_back_as_given() {
        let line = command_line(
            Path::new(r"C:\Program Files\noos\noos.exe"),
            &[
                OsStr::new("start"),
                OsStr::new("two words"),
                OsStr::new(r#"say "hi""#),
                OsStr::new(r"C:\dir\"),
                OsStr::new(r"a\\b"),
                OsStr::new(""),
            ],
        );
        assert_eq!(
            text(line),
            r#""C:\Program Files\noos\noos.exe" start "two words" "say \"hi\"" "C:\dir\\" a\\b """#
        );
    }
}
