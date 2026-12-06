//! The command the tests of `noos run` run on a member, built by cargo like noos itself, so a test
//! runs the same program on every platform and writes no program of its own.
//!
//! Its arguments are steps, done in order, after which it exits 0:
//!
//! - `out <TEXT>` and `err <TEXT>` write `<TEXT>` and a newline to stdout or stderr.
//! - `cwd` prints the directory it runs in, `env <NAME>` the variable's value or `<unset>`, and
//!   `uid` the ID of the user it runs as, `-` off Unix.
//! - `cat` copies stdin to stdout until stdin ends.
//! - `bytes <N>` writes `N` bytes to stdout: byte `i` is `i % 251`.
//! - `pid <FILE>` writes its process ID to `<FILE>`.
//! - `sleep <SECONDS>` waits.
//! - `exit <CODE>` exits with `<CODE>`, and `signal <N>` kills itself with signal `N`, on Unix.
//! - `args` prints each argument after it, one per line, as the hex of its bytes, and stops.

use std::{
    ffi::OsString,
    io::{self, Read, Write},
    process::ExitCode,
    time::Duration,
};

/// The bytes of `arg`, exactly as they were given on Unix, and as UTF-8 elsewhere.
fn bytes_of(arg: &OsString) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        arg.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        arg.to_string_lossy().into_owned().into_bytes()
    }
}

fn text(arg: Option<OsString>, step: &str) -> String {
    arg.unwrap_or_else(|| panic!("`{step}` takes a value"))
        .to_string_lossy()
        .into_owned()
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();

    while let Some(step) = args.next() {
        let step = step.to_string_lossy().into_owned();
        match step.as_str() {
            "out" => {
                writeln!(stdout, "{}", text(args.next(), &step)).expect("write stdout");
                stdout.flush().expect("flush stdout");
            }
            "err" => {
                writeln!(stderr, "{}", text(args.next(), &step)).expect("write stderr");
                stderr.flush().expect("flush stderr");
            }
            "cwd" => {
                let cwd = std::env::current_dir().expect("the current directory");
                writeln!(stdout, "{}", cwd.display()).expect("write stdout");
            }
            "env" => {
                let name = text(args.next(), &step);
                let value = std::env::var(&name).unwrap_or_else(|_| "<unset>".to_owned());
                writeln!(stdout, "{value}").expect("write stdout");
            }
            "uid" => {
                #[cfg(unix)]
                let uid = rustix::process::getuid().as_raw().to_string();
                #[cfg(not(unix))]
                let uid = "-".to_owned();
                writeln!(stdout, "{uid}").expect("write stdout");
            }
            "cat" => {
                let mut stdin = io::stdin();
                let mut chunk = [0; 4096];
                loop {
                    let read = stdin.read(&mut chunk).expect("read stdin");
                    if read == 0 {
                        break;
                    }
                    stdout.write_all(&chunk[..read]).expect("write stdout");
                    stdout.flush().expect("flush stdout");
                }
            }
            "bytes" => {
                let count: usize = text(args.next(), &step).parse().expect("a count");
                let bytes: Vec<u8> = (0..count).map(|i| (i % 251) as u8).collect();
                stdout.write_all(&bytes).expect("write stdout");
                stdout.flush().expect("flush stdout");
            }
            "pid" => {
                let file = args.next().expect("`pid` takes a file");
                std::fs::write(file, std::process::id().to_string()).expect("write the pid");
            }
            "sleep" => {
                let seconds: u64 = text(args.next(), &step).parse().expect("seconds");
                std::thread::sleep(Duration::from_secs(seconds));
            }
            "exit" => {
                let code: i32 = text(args.next(), &step).parse().expect("an exit code");
                std::process::exit(code);
            }
            "signal" => {
                let signal: i32 = text(args.next(), &step).parse().expect("a signal");
                #[cfg(unix)]
                {
                    // At this process, which is what this step is for. A signal sent to the
                    // sender itself arrives before the call returns.
                    let signal =
                        rustix::process::Signal::from_named_raw(signal).expect("a named signal");
                    let _ = rustix::process::kill_process(rustix::process::getpid(), signal);
                }
                #[cfg(not(unix))]
                panic!("no signal {signal} off Unix");
            }
            "args" => {
                for arg in args.by_ref() {
                    let hex: String = bytes_of(&arg).iter().map(|b| format!("{b:02x}")).collect();
                    writeln!(stdout, "{hex}").expect("write stdout");
                }
            }
            other => panic!("no such step {other:?}"),
        }
    }

    ExitCode::SUCCESS
}
