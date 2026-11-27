use std::io;
use std::process::ExitCode;

use clap::Parser;
use noos_cli::{App, Cli, run};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli, &mut App::new(), &mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        // The reader went away (e.g. `noos net | head`); nothing left to report.
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("noos: {err}");
            ExitCode::FAILURE
        }
    }
}
