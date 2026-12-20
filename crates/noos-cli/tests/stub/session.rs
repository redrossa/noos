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
