//! A 9P2000.L client on the command line, for demos of the file tree a node serves: built from the
//! client the tests read the tree with, `tests/cli/ninep.rs`, by cargo like noos itself.
//!
//! `noos-test-9p <SOCKET> ls [PATH]` prints the names in a directory, one per line, and
//! `noos-test-9p <SOCKET> cat <PATH>...` prints what each file reads. A failure prints
//! `noos-test-9p: <PATH>: <errno>` on stderr and exits 1. Linux and macOS only.

#[cfg(unix)]
#[allow(dead_code)]
#[path = "../cli/ninep.rs"]
mod ninep;

use std::process::ExitCode;

#[cfg(unix)]
fn main() -> ExitCode {
    use std::io::Write;

    use ninep::{Client, Error};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let (socket, command, paths) = match args.as_slice() {
        [socket, command, paths @ ..] => (socket, command.as_str(), paths),
        _ => return usage(),
    };
    let mut client = match Client::connect(std::path::Path::new(socket)) {
        Ok(client) => client,
        Err(err) => return failed(socket, &err),
    };

    let errno = |path: &str, err: Error| match err {
        Error::Errno(errno) => failed(path, &errno_name(errno)),
        err => failed(path, &err),
    };
    let mut out = std::io::stdout().lock();
    match (command, paths) {
        ("ls", [] | [_]) => {
            let path = paths.first().map_or("", String::as_str);
            match client.list(path) {
                Ok(names) => {
                    for name in names {
                        let _ = writeln!(out, "{name}");
                    }
                }
                Err(err) => return errno(path, err),
            }
        }
        ("cat", [_, ..]) => {
            for path in paths {
                match client.read(path) {
                    Ok(bytes) => {
                        let _ = out.write_all(&bytes);
                    }
                    Err(err) => return errno(path, err),
                }
            }
        }
        _ => return usage(),
    }
    ExitCode::SUCCESS
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("noos-test-9p: Linux and macOS only");
    ExitCode::FAILURE
}

#[cfg(unix)]
fn usage() -> ExitCode {
    eprintln!("usage: noos-test-9p <SOCKET> ls [PATH] | cat <PATH>...");
    ExitCode::from(2)
}

#[cfg(unix)]
fn failed(what: &str, err: &dyn std::fmt::Display) -> ExitCode {
    eprintln!("noos-test-9p: {what}: {err}");
    ExitCode::FAILURE
}

/// The name of a Linux errno, as 9P2000.L gives it.
#[cfg(unix)]
fn errno_name(errno: u32) -> String {
    match errno {
        ninep::ENOENT => "ENOENT".to_owned(),
        ninep::EIO => "EIO".to_owned(),
        ninep::EACCES => "EACCES".to_owned(),
        ninep::EHOSTUNREACH => "EHOSTUNREACH".to_owned(),
        errno => format!("errno {errno}"),
    }
}
