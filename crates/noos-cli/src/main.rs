use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use noos_cli::{
    App, Cli, RUN_FAILURE, command_exit, is_run_failure, is_usage_error, run, usage_exit_code,
};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().collect();
    // How a command run from an elevated shell on Windows starts the node as the user. It shares
    // that command's console and says nothing: the command says what failed itself.
    #[cfg(windows)]
    if let Some(file) = noos_cli::start_as_user_file(&args) {
        return match App::new().start_as_user(&file) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        // Help and the version, which are no errors, and usage errors, which `noos run` exits 255
        // with rather than 2, so they can't be mistaken for its command's exit code.
        Err(err) => {
            let _ = err.print();
            let code = if err.use_stderr() {
                usage_exit_code(&args, err.exit_code())
            } else {
                err.exit_code()
            };
            std::process::exit(code);
        }
    };

    // The lock is released before a failure is reported, so whatever the command wrote
    // itself is already there.
    let result = {
        let mut out = io::stdout().lock();
        run(cli, &mut App::new(), &mut out)
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        // The reader went away (e.g. `noos invite | head`); nothing left to report.
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        // `noos run` exits with its command's exit code, which may not fit in a byte on Windows,
        // and says nothing about it.
        Err(err) if let Some(code) = command_exit(&err) => {
            let _ = io::stdout().flush();
            std::process::exit(code);
        }
        Err(err) => {
            eprintln!("noos: {err}");
            // A usage error a command found itself, rather than clap, exits as clap's do, and
            // `noos run`'s own failures exit 255.
            if is_run_failure(&err) {
                ExitCode::from(RUN_FAILURE)
            } else if is_usage_error(&err) {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
