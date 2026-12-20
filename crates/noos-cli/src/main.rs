use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use noos_cli::{
    App, Cli, RUN_FAILURE, command_exit, is_run_failure, is_usage_error, run, usage_exit_code,
};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().collect();
    #[cfg(windows)]
    if let Some(file) = noos_cli::start_as_user_file(&args) {
        return match App::new().start_as_user(&file) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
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

    let result = {
        let mut out = io::stdout().lock();
        run(cli, &mut App::new(), &mut out)
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(err) if let Some(code) = command_exit(&err) => {
            let _ = io::stdout().flush();
            std::process::exit(code);
        }
        Err(err) => {
            eprintln!("noos: {err}");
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
