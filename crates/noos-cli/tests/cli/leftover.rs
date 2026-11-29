//! A leftover file at the node's socket path: what a node that crashed, or anything else, left
//! where the socket goes, while no node is running.
//!
//! It is no node, whatever kind of file it is. The commands that report on a node (`noos net`,
//! `noos ping`, `noos resources`) say the node is not running, `noos stop` has nothing to stop, `noos status` says
//! `not running`, and the commands that need a node start one the same way as with no leftover,
//! replacing the leftover with the new node's socket.
//!
//! Each kind of leftover is tried: a socket nothing listens on, a regular file, and an empty
//! directory. A directory that holds something is not removed, because whatever is in it is not
//! noos's to delete, so the commands that start a node fail and leave it as it was.

use std::{os::unix::fs::FileTypeExt, path::Path};

use tempfile::TempDir;

use crate::common::{Inviter, Noos, STRANGER_HEX, data_dir_is_taken, node_running};

/// What is left at the socket path.
#[derive(Debug, Clone, Copy)]
enum Leftover {
    /// A socket that was bound and then dropped, the way a killed node leaves its own.
    Socket,
    /// A regular file.
    File,
    /// An empty directory.
    Directory,
}

const LEFTOVERS: [Leftover; 3] = [Leftover::Socket, Leftover::File, Leftover::Directory];

impl Leftover {
    /// Put this leftover at `path`.
    fn make(self, path: &Path) {
        match self {
            Leftover::Socket => {
                // std's listener does not unlink its file on drop, so the socket stays behind.
                let listener = std::os::unix::net::UnixListener::bind(path)
                    .unwrap_or_else(|err| panic!("bind {}: {err}", path.display()));
                drop(listener);
            }
            Leftover::File => std::fs::write(path, b"leftover")
                .unwrap_or_else(|err| panic!("write {}: {err}", path.display())),
            Leftover::Directory => std::fs::create_dir(path)
                .unwrap_or_else(|err| panic!("create {}: {err}", path.display())),
        }
    }
}

/// A `NOOS_HOME` with no node running and `leftover` at its socket path.
fn home_with(leftover: Leftover) -> TempDir {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let run = Noos::in_dir(&dir);
    let config = run.config();
    config.create_data_dir().expect("create the data directory");
    leftover.make(&config.socket_path);
    assert!(
        std::fs::symlink_metadata(&config.socket_path).is_ok(),
        "the {leftover:?} is at the socket path",
    );
    dir
}

/// Whether the socket path holds a socket a node answers on.
fn holds_a_live_socket(run: &Noos) -> bool {
    let socket = &run.config().socket_path;
    let is_socket = std::fs::symlink_metadata(socket)
        .map(|meta| meta.file_type().is_socket())
        .unwrap_or(false);

    is_socket && node_running(run.config())
}

/// `noos net` and `noos ping` find no node behind any leftover: exit 1, the reason on stderr, and
/// nothing on stdout.
#[test]
fn net_and_ping_with_a_leftover_say_the_node_is_not_running() {
    for leftover in LEFTOVERS {
        for args in [&["net"][..], &["ping", STRANGER_HEX][..]] {
            let dir = home_with(leftover);
            let mut run = Noos::in_dir(&dir);

            run.args(args)
                .assert()
                .code(1)
                .stdout("")
                .stderr("noos: the node is not running\n");

            assert!(
                !node_running(run.config()),
                "`noos {}` started a node over a {leftover:?}",
                args[0],
            );
        }
    }
}

/// `noos resources` reports on a node like `noos net`, so it finds no node behind any leftover
/// either: exit 1, the reason on stderr, nothing on stdout, and no node started.
#[test]
fn resources_with_a_leftover_says_the_node_is_not_running() {
    for leftover in LEFTOVERS {
        let dir = home_with(leftover);
        let mut run = Noos::in_dir(&dir);

        run.arg("resources")
            .assert()
            .code(1)
            .stdout("")
            .stderr("noos: the node is not running\n");

        assert!(
            !node_running(run.config()),
            "`noos resources` started a node over a {leftover:?}",
        );
    }
}

/// `noos stop` finds nothing to stop behind any leftover: exit 0, nothing printed.
#[test]
fn stop_with_a_leftover_does_nothing() {
    for leftover in LEFTOVERS {
        let dir = home_with(leftover);
        let mut run = Noos::in_dir(&dir);

        run.arg("stop").assert().success().stdout("").stderr("");

        assert!(
            !node_running(run.config()),
            "`noos stop` started a node over a {leftover:?}",
        );
    }
}

/// `noos status` reads the lock, so a leftover is `not running`, exit 0.
#[test]
fn status_with_a_leftover_is_not_running() {
    for leftover in LEFTOVERS {
        let dir = home_with(leftover);
        let mut run = Noos::in_dir(&dir);

        run.arg("status")
            .assert()
            .success()
            .stdout("not running\n")
            .stderr("");
    }
}

/// The commands that need a node, with what they answer from a node that was just started, as in
/// `autostart.rs`: `(name, args, exit code, stdout is empty, stderr)`.
fn node_commands(inviter: &Inviter) -> Vec<(&'static str, Vec<String>, i32, bool, &'static str)> {
    vec![
        ("start", vec![], 0, true, ""),
        ("invite", vec![], 0, false, ""),
        ("join", vec![inviter.invite().to_string()], 0, true, ""),
        (
            "leave",
            vec![],
            1,
            true,
            "noos: this node is not in a network\n",
        ),
    ]
}

/// `noos start`, `noos invite`, `noos join` and `noos leave` start the node over any leftover the
/// same way as with none, and the leftover is replaced by the running node's socket.
#[test]
fn commands_that_need_a_node_start_one_over_a_leftover() {
    let inviter = Inviter::spawn();

    for leftover in LEFTOVERS {
        for (name, args, code, quiet, stderr) in node_commands(&inviter) {
            let dir = home_with(leftover);
            let mut run = Noos::in_dir(&dir);

            let output = run
                .arg(name)
                .args(&args)
                .output()
                .expect("run the noos binary");
            let out = String::from_utf8_lossy(&output.stdout);
            let err = String::from_utf8_lossy(&output.stderr);

            assert_eq!(
                output.status.code(),
                Some(code),
                "`noos {name}` over a {leftover:?}: {err}",
            );
            assert_eq!(err, stderr, "`noos {name}` over a {leftover:?}");
            assert_eq!(
                out.is_empty(),
                quiet,
                "`noos {name}` over a {leftover:?} printed {out:?}",
            );
            assert!(
                holds_a_live_socket(&run),
                "`noos {name}` replaced the {leftover:?} with a node's socket",
            );
            assert!(
                data_dir_is_taken(run.config()),
                "`noos {name}` left a node running over a {leftover:?}",
            );
        }
    }
}

/// A directory with something in it is not noos's to delete: `noos start` fails with exit 1 and one
/// `noos: ` line, starts no node, and leaves the directory and what is in it alone.
#[test]
fn start_over_a_directory_with_contents_fails_and_keeps_it() {
    let dir = home_with(Leftover::Directory);
    let mut run = Noos::in_dir(&dir);
    let kept = run.config().socket_path.join("kept");
    std::fs::write(&kept, b"mine").expect("put a file in the directory");

    let output = run.arg("start").output().expect("run the noos binary");
    let err = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(1), "{err}");
    assert!(output.stdout.is_empty(), "printed {:?}", output.stdout);
    assert!(
        err.starts_with("noos: ") && err.ends_with('\n') && err.lines().count() == 1,
        "one error line: {err:?}",
    );
    assert!(!node_running(run.config()), "no node runs");
    assert_eq!(
        std::fs::read(&kept).expect("the file in the directory is still there"),
        b"mine",
    );
}
