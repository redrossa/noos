//! Runs a command in a new session, as a terminal runs its shell, so a test can send a signal to
//! every process of that session without reaching the test's own: built by cargo like noos itself.
//!
//! `noos-test-session <PROGRAM> [ARGS]...` starts a new session, prints its ID, which is its own
//! process ID, and a newline on stdout, then becomes `<PROGRAM>` with `<ARGS>`, keeping that ID. A
//! failure prints `noos-test-session: <error>` on stderr and exits 1. Linux and macOS only:
//! elsewhere it always fails.

use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    use std::{io::Write, os::unix::process::CommandExt, process::Command};

    let mut args = std::env::args_os().skip(1);
    let Some(program) = args.next() else {
        return fail("usage: noos-test-session <PROGRAM> [ARGS]...");
    };

    let session = match rustix::process::setsid() {
        Ok(session) => session,
        Err(err) => return fail(&format!("setsid: {err}")),
    };
    let mut stdout = std::io::stdout();
    if let Err(err) = writeln!(stdout, "{}", session.as_raw_nonzero()).and_then(|()| stdout.flush())
    {
        return fail(&format!("stdout: {err}"));
    }

    // Only returns if it failed.
    let err = Command::new(&program).args(args).exec();
    fail(&format!("{}: {err}", program.to_string_lossy()))
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    fail("sessions are Unix's")
}

fn fail(message: &str) -> ExitCode {
    eprintln!("noos-test-session: {message}");
    ExitCode::FAILURE
}
