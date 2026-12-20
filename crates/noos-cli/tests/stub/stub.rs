
use std::{env, fs, io::Write, process::ExitCode};

fn var(name: &str) -> String {
    env::var(name).unwrap_or_default()
}

fn main() -> ExitCode {
    let command = env::args().nth(1).unwrap_or_default();
    let log = var("STUB_NOOS_LOG");
    if !log.is_empty() {
        let exe = env::current_exe().expect("the stub's path");
        let line = format!(
            "{VERSION} {command} {} {}\n",
            exe.display(),
            var("NOOS_HOME")
        );
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .and_then(|mut file| file.write_all(line.as_bytes()))
            .expect("append to STUB_NOOS_LOG");
    }
    let fail = format!(" {} ", var("STUB_NOOS_FAIL"));
    if command != "--version" {
        eprintln!("stub noos {VERSION} {command} on stderr");
    }
    if command == "stop" || command == "start" {
        println!("stub noos {VERSION} {command} on stdout");
    }
    if fail.contains(&format!(" {VERSION}:{command} ")) {
        return ExitCode::from(1);
    }
    let state = var("STUB_NOOS_STATE");
    match command.as_str() {
        "--version" => println!("noos {VERSION}"),
        "status" => {
            let running =
                !state.is_empty() && fs::read_to_string(&state).is_ok_and(|s| s == "running");
            println!("{}", if running { "running" } else { "not running" });
        }
        "stop" => fs::write(&state, "not running").expect("write STUB_NOOS_STATE"),
        "start" => fs::write(&state, "running").expect("write STUB_NOOS_STATE"),
        _ => return ExitCode::from(2),
    }
    ExitCode::SUCCESS
}
