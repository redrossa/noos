use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

#[path = "tree.rs"]
mod tree;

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

fn print_step(step: &str, args: &mut dyn Iterator<Item = OsString>) -> bool {
    use std::fmt::Write as _;
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();

    match step {
        "out" => {
            writeln!(stdout, "{}", text(args.next(), step)).expect("write stdout");
            stdout.flush().expect("flush stdout");
        }
        "err" => {
            writeln!(stderr, "{}", text(args.next(), step)).expect("write stderr");
            stderr.flush().expect("flush stderr");
        }
        "cwd" => {
            let cwd = std::env::current_dir().expect("the current directory");
            writeln!(stdout, "{}", cwd.display()).expect("write stdout");
        }
        "env" => {
            let name = text(args.next(), step);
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
            let count: usize = text(args.next(), step).parse().expect("a count");
            let bytes: Vec<u8> = (0..count)
                .map(|i| u8::try_from(i % 251).expect("a byte"))
                .collect();
            stdout.write_all(&bytes).expect("write stdout");
            stdout.flush().expect("flush stdout");
        }
        "args" => {
            for arg in &mut *args {
                let hex: String = bytes_of(&arg).iter().fold(String::new(), |mut text, b| {
                    let _ = write!(text, "{b:02x}");
                    text
                });
                writeln!(stdout, "{hex}").expect("write stdout");
            }
        }
        "tree" => {
            let cwd = std::env::current_dir().expect("the current directory");
            for line in tree::tree_lines(&cwd) {
                writeln!(stdout, "{line}").expect("write stdout");
            }
            stdout.flush().expect("flush stdout");
        }
        "mode" => {
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                let cwd = std::env::current_dir().expect("the current directory");
                let meta = std::fs::metadata(cwd).expect("the current directory");
                format!("{:o}", meta.permissions().mode() & 0o7777)
            };
            #[cfg(not(unix))]
            let mode = "-".to_owned();
            writeln!(stdout, "{mode}").expect("write stdout");
        }
        _ => return false,
    }
    true
}

fn act_step(step: &str, args: &mut dyn Iterator<Item = OsString>) -> bool {
    match step {
        "pid" => {
            let file = args.next().expect("`pid` takes a file");
            std::fs::write(file, std::process::id().to_string()).expect("write the pid");
        }
        "sleep" => {
            let seconds: u64 = text(args.next(), step).parse().expect("seconds");
            std::thread::sleep(Duration::from_secs(seconds));
        }
        "exit" => {
            let code: i32 = text(args.next(), step).parse().expect("an exit code");
            std::process::exit(code);
        }
        "signal" => {
            let signal: i32 = text(args.next(), step).parse().expect("a signal");
            #[cfg(unix)]
            {
                let signal =
                    rustix::process::Signal::from_named_raw(signal).expect("a named signal");
                let _ = rustix::process::kill_process(rustix::process::getpid(), signal);
            }
            #[cfg(not(unix))]
            panic!("no signal {signal} off Unix");
        }
        "write" => {
            let path = PathBuf::from(args.next().expect("`write` takes a path"));
            let contents = args.next().expect("`write` takes text");
            std::fs::write(&path, bytes_of(&contents)).expect("write the file");
        }
        "mkdir" => {
            let path = args.next().expect("`mkdir` takes a path");
            std::fs::create_dir(path).expect("make the folder");
        }
        "remove" => {
            let path = PathBuf::from(args.next().expect("`remove` takes a path"));
            let meta = std::fs::symlink_metadata(&path).expect("something to remove");
            if meta.is_dir() {
                std::fs::remove_dir_all(&path).expect("remove the folder");
            } else {
                std::fs::remove_file(&path).expect("remove the file");
            }
        }
        "link" => {
            let target = args.next().expect("`link` takes a target");
            let path = args.next().expect("`link` takes a path");
            tree::symlink(Path::new(&target), Path::new(&path)).expect("make the link");
        }
        "chmod" => {
            let path = args.next().expect("`chmod` takes a path");
            let mode = u32::from_str_radix(&text(args.next(), step), 8).expect("a mode");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                    .expect("set the mode");
            }
            #[cfg(not(unix))]
            let _ = (path, mode);
        }
        "wait" => {
            let path = PathBuf::from(args.next().expect("`wait` takes a path"));
            let deadline = Instant::now() + Duration::from_secs(60);
            while !path.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        _ => return false,
    }
    true
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);

    while let Some(step) = args.next() {
        let step = step.to_string_lossy().into_owned();
        assert!(
            print_step(&step, &mut args) || act_step(&step, &mut args),
            "no such step {step:?}"
        );
    }

    ExitCode::SUCCESS
}
