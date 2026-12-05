use std::io;
use std::process::ExitCode;

use clap::Parser;
use noos_cli::{App, Cli, is_usage_error, run};

fn main() -> ExitCode {
    let cli = Cli::parse();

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
        Err(err) => {
            eprintln!("noos: {err}");
            // A usage error a command found itself, rather than clap, exits as clap's do.
            if is_usage_error(&err) {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
