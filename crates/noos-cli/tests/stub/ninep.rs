//! A 9P2000.L client on the command line, for demos of the file tree a node serves: built from the
//! client the tests read the tree with, `tests/cli/ninep.rs`, by cargo like noos itself.
//!
//! `noos-test-9p <SOCKET> ls [PATH]` prints the names in a directory, one per line,
//! `noos-test-9p <SOCKET> cat <PATH>...` prints what each file reads, and
//! `noos-test-9p <SOCKET> start <PATH> <LINE>` opens the file to read and write, writes `<LINE>`
//! and a newline to it, and prints what the same open reads then, as a `run/new` wants. For the
//! tree on a TCP address, `noos-test-9p <IP>:<PORT> <TOKEN_FILE> ...` attaches with the token in
//! that file, such as a node's `9p-token`. A failure prints `noos-test-9p: <PATH>: <errno>` on
//! stderr and exits 1. A Unix socket on Linux and macOS only.

#[path = "../cli/ninep.rs"]
mod ninep;

use std::{io::Write, net::SocketAddr, process::ExitCode};

use ninep::{Client, Error};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((target, rest)) = args.split_first() else {
        return usage();
    };
    let (client, rest) = match target.parse::<SocketAddr>() {
        Ok(address) => {
            let Some((token_file, rest)) = rest.split_first() else {
                return usage();
            };
            let token = match std::fs::read_to_string(token_file) {
                Ok(token) => token,
                Err(err) => return failed(token_file, &err),
            };
            (Client::connect_tcp(address, token.trim_end()), rest)
        }
        Err(_) => (connect_socket(target), rest),
    };
    let (command, paths) = match rest {
        [command, paths @ ..] => (command.as_str(), paths),
        _ => return usage(),
    };
    let errno = |path: &str, err: Error| match err {
        Error::Errno(errno) => failed(path, &errno_name(errno)),
        err @ Error::Io(_) => failed(path, &err),
    };
    let mut client = match client {
        Ok(client) => client,
        Err(err) => return errno(target, err),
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
        ("start", [path, line]) => {
            let started = client.open(path, ninep::O_RDWR).and_then(|fid| {
                let read = client
                    .write_fid(fid, format!("{line}\n").as_bytes())
                    .and_then(|_| client.read_fid(fid));
                let _ = client.clunk(fid);
                read
            });
            match started {
                Ok(bytes) => {
                    let _ = out.write_all(&bytes);
                }
                Err(err) => return errno(path, err),
            }
        }
        _ => return usage(),
    }
    ExitCode::SUCCESS
}

/// A client of the tree on the Unix socket `socket`.
#[cfg(unix)]
fn connect_socket(socket: &str) -> ninep::Result<Client> {
    Client::connect(std::path::Path::new(socket))
}

#[cfg(not(unix))]
fn connect_socket(_socket: &str) -> ninep::Result<Client> {
    Err(Error::Io(std::io::Error::other(
        "a Unix socket on Linux and macOS only",
    )))
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: noos-test-9p <SOCKET> | <IP>:<PORT> <TOKEN_FILE>  ls [PATH] | cat <PATH>... | start <PATH> <LINE>"
    );
    ExitCode::from(2)
}

fn failed(what: &str, err: &dyn std::fmt::Display) -> ExitCode {
    eprintln!("noos-test-9p: {what}: {err}");
    ExitCode::FAILURE
}

/// The name of a Linux errno, as 9P2000.L gives it.
fn errno_name(errno: u32) -> String {
    match errno {
        ninep::ENOENT => "ENOENT".to_owned(),
        ninep::EIO => "EIO".to_owned(),
        ninep::EACCES => "EACCES".to_owned(),
        ninep::EINVAL => "EINVAL".to_owned(),
        ninep::ENOSPC => "ENOSPC".to_owned(),
        ninep::EHOSTUNREACH => "EHOSTUNREACH".to_owned(),
        errno => format!("errno {errno}"),
    }
}
