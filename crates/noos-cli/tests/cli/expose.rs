//! `noos expose`, `noos unexpose` and `noos exposed`: the names a node offers its Unix sockets
//! to its members under, and where it keeps them.
//!
//! Exposing only records a name and a path, so most of these tests need no socket at all: what
//! a member does with a name is `forward.rs`'s. Windows has no Unix sockets for a node to offer,
//! so there `noos expose` refuses to run, and `noos unexpose` and `noos exposed` have only the
//! empty list to work with.

use std::process::Output;

use crate::common::Noos;
#[cfg(unix)]
use crate::common::{Inviter, joined_node};

/// What `noos <args>` exited with, printed and said.
fn run(noos: &mut Noos, args: &[&str]) -> Output {
    noos.reset_args()
        .args(args)
        .output()
        .expect("run the noos binary")
}

/// Run `noos <args>` and expect it to exit 0 and say nothing on stderr. Returns its stdout.
fn stdout_of(noos: &mut Noos, args: &[&str]) -> String {
    let output = run(noos, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "`noos {}` failed: {stderr}",
        args.join(" ")
    );
    assert_eq!(stderr, "", "`noos {}` said something", args.join(" "));

    String::from_utf8(output.stdout).expect("UTF-8 output")
}

/// Run `noos <args>` and expect it to fail with exit 1, print nothing, and say exactly `error`.
fn fails_with(noos: &mut Noos, args: &[&str], error: &str) {
    let output = run(noos, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "`noos {}`: {stderr}",
        args.join(" ")
    );
    assert_eq!(stderr, error, "`noos {}`", args.join(" "));
    assert!(
        output.stdout.is_empty(),
        "`noos {}` printed",
        args.join(" ")
    );
}

/// `noos exposed`'s output for `entries`, in the order given: each name padded to the longest
/// name's length plus two, then its path.
#[cfg(unix)]
fn listing(entries: &[(&str, &std::path::Path)]) -> String {
    use std::fmt::Write as _;
    let width = entries
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(0)
        + 2;
    entries
        .iter()
        .fold(String::new(), |mut text, (name, path)| {
            let _ = writeln!(text, "{name:width$}{}", path.display());
            text
        })
}

/// `noos exposed` prints nothing, and exits 0, when nothing is exposed.
#[test]
fn exposed_prints_nothing_when_nothing_is_exposed() {
    let mut noos = Noos::new();

    assert_eq!(stdout_of(&mut noos, &["exposed"]), "");
}

/// `noos unexpose` of a name that isn't exposed fails with exit 1 and says so.
#[test]
fn unexposing_a_name_that_is_not_exposed_fails() {
    let mut noos = Noos::new();

    fails_with(
        &mut noos,
        &["unexpose", "web"],
        "noos: web is not exposed\n",
    );
}

/// A name that isn't 1 to 32 lowercase letters, digits and `-`, starting with a letter, is a
/// usage error, exit 2, for each command that takes a name.
#[test]
fn a_name_that_is_not_valid_is_a_usage_error() {
    for name in [
        "Web",
        "1web",
        "web_1",
        "abcdefghijklmnopqrstuvwxyz0123456",
        "",
    ] {
        for args in [vec!["expose", name, "web.sock"], vec!["unexpose", name]] {
            let output = Noos::new().args(&args).output().expect("run noos");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(2), "`noos {args:?}`: {stderr}");
            assert!(
                stderr.starts_with("error: invalid value"),
                "clap's usage error for `noos {args:?}`: {stderr}",
            );
            assert_eq!(output.stdout, b"");
        }
    }
}

/// `noos expose <NAME> <PATH>` prints nothing and exits 0, and `noos exposed` then lists the name
/// with the path, which need not exist yet.
#[cfg(unix)]
#[test]
fn exposing_a_path_prints_nothing_and_lists_it() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let path = sockets.path().join("web.sock");
    let mut noos = Noos::new();

    let path_arg = path.to_str().expect("a UTF-8 path");
    assert_eq!(stdout_of(&mut noos, &["expose", "web", path_arg]), "");

    assert!(!path.exists(), "exposing creates nothing at the path");
    assert_eq!(
        stdout_of(&mut noos, &["exposed"]),
        listing(&[("web", &path)])
    );
}

/// A relative path is taken relative to the directory `noos expose` runs in, and kept absolute,
/// without `.` or `..` parts.
#[cfg(unix)]
#[test]
fn a_relative_path_is_kept_absolute() {
    let cwd = tempfile::tempdir().expect("a directory to run in");
    // The directory as the system names it, which is what a relative path is relative to.
    let cwd_path = cwd.path().canonicalize().expect("the directory's path");
    let mut noos = Noos::new();
    noos.current_dir(&cwd_path);

    stdout_of(&mut noos, &["expose", "web", "web.sock"]);
    stdout_of(&mut noos, &["expose", "db", "./sub/../db/./db.sock"]);

    assert_eq!(
        stdout_of(&mut noos, &["exposed"]),
        listing(&[
            ("db", &cwd_path.join("db/db.sock")),
            ("web", &cwd_path.join("web.sock")),
        ]),
    );
}

/// Exposing a name that is already exposed replaces its path.
#[cfg(unix)]
#[test]
fn exposing_a_name_again_replaces_its_path() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let first = sockets.path().join("first.sock");
    let second = sockets.path().join("second.sock");
    let mut noos = Noos::new();

    stdout_of(&mut noos, &["expose", "web", first.to_str().unwrap()]);
    stdout_of(&mut noos, &["expose", "web", second.to_str().unwrap()]);

    assert_eq!(
        stdout_of(&mut noos, &["exposed"]),
        listing(&[("web", &second)])
    );
}

/// `noos exposed` lists one line per name, ordered by name, each padded to the longest name's
/// length plus two.
#[cfg(unix)]
#[test]
fn exposed_lists_names_in_order_padded_to_the_longest() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let mut noos = Noos::new();
    let names = ["web", "a", "postgres-main", "agent"];
    for name in names {
        let path = sockets.path().join(format!("{name}.sock"));
        stdout_of(&mut noos, &["expose", name, path.to_str().unwrap()]);
    }

    let output = stdout_of(&mut noos, &["exposed"]);

    let a = sockets.path().join("a.sock");
    let agent = sockets.path().join("agent.sock");
    let postgres = sockets.path().join("postgres-main.sock");
    let web = sockets.path().join("web.sock");
    assert_eq!(
        output,
        listing(&[
            ("a", &a),
            ("agent", &agent),
            ("postgres-main", &postgres),
            ("web", &web),
        ]),
    );
    assert!(
        output.starts_with(&format!("a{}{}\n", " ".repeat(14), a.display())),
        "`a` is padded to 13 + 2 characters: {output:?}",
    );
}

/// A path inside the node's data folder is refused, judged by its absolute path without
/// following symbolic links: exit 1, the path in the error, and nothing changed.
#[cfg(unix)]
#[test]
fn a_path_inside_the_data_folder_is_refused() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let outside = sockets.path().join("web.sock");
    let mut noos = Noos::new();
    stdout_of(&mut noos, &["expose", "web", outside.to_str().unwrap()]);
    let data_dir = noos.config().data_dir.clone();

    let inside = [
        // The node's own control socket.
        noos.config().socket_path.clone(),
        data_dir.join("web.sock"),
        data_dir.join("deeper/web.sock"),
        // The folder itself.
        data_dir.clone(),
    ];
    for path in &inside {
        fails_with(
            &mut noos,
            &["expose", "web", path.to_str().unwrap()],
            &format!(
                "noos: {} is inside the node's data folder\n",
                path.display()
            ),
        );
        fails_with(
            &mut noos,
            &["expose", "other", path.to_str().unwrap()],
            &format!(
                "noos: {} is inside the node's data folder\n",
                path.display()
            ),
        );
    }

    // `..` parts are resolved before it is judged, and the error names the path they lead to.
    let parent = data_dir.parent().expect("the data folder has a parent");
    let name = data_dir.file_name().expect("the data folder has a name");
    let roundabout = format!(
        "{}/../{}/web.sock",
        data_dir.display(),
        name.to_str().unwrap()
    );
    fails_with(
        &mut noos,
        &["expose", "web", &roundabout],
        &format!(
            "noos: {} is inside the node's data folder\n",
            parent.join(name).join("web.sock").display()
        ),
    );

    assert_eq!(
        stdout_of(&mut noos, &["exposed"]),
        listing(&[("web", &outside)]),
        "nothing changed",
    );
}

/// A path that only reaches the data folder through a symbolic link is judged by its own absolute
/// path, so exposing it works: what stops it is the node refusing to connect to it, which
/// `forward.rs` checks.
#[cfg(unix)]
#[test]
fn a_path_through_a_link_to_the_data_folder_is_exposed() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let mut noos = Noos::new();
    stdout_of(&mut noos, &["exposed"]);
    let link = sockets.path().join("link");
    std::os::unix::fs::symlink(&noos.config().data_dir, &link).expect("link to the data folder");
    let path = link.join("noos.sock");

    stdout_of(&mut noos, &["expose", "web", path.to_str().unwrap()]);

    assert_eq!(
        stdout_of(&mut noos, &["exposed"]),
        listing(&[("web", &path)])
    );
}

/// `noos unexpose` stops offering a name, prints nothing and exits 0; the others stay.
#[cfg(unix)]
#[test]
fn unexposing_a_name_stops_listing_it() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let web = sockets.path().join("web.sock");
    let db = sockets.path().join("db.sock");
    let mut noos = Noos::new();
    stdout_of(&mut noos, &["expose", "web", web.to_str().unwrap()]);
    stdout_of(&mut noos, &["expose", "db", db.to_str().unwrap()]);

    assert_eq!(stdout_of(&mut noos, &["unexpose", "web"]), "");

    assert_eq!(stdout_of(&mut noos, &["exposed"]), listing(&[("db", &db)]));
    fails_with(
        &mut noos,
        &["unexpose", "web"],
        "noos: web is not exposed\n",
    );
}

/// Exposed names are kept in the node's data folder, so they are still there after the node
/// restarts.
#[cfg(unix)]
#[test]
fn exposed_names_survive_a_restart() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let web = sockets.path().join("web.sock");
    let mut noos = Noos::new();
    stdout_of(&mut noos, &["expose", "web", web.to_str().unwrap()]);

    stdout_of(&mut noos, &["stop"]);
    assert!(
        noos.config().exposed_path().exists(),
        "kept in the data folder"
    );

    assert_eq!(
        stdout_of(&mut noos, &["exposed"]),
        listing(&[("web", &web)])
    );
}

/// The file that keeps them is the node's user's alone, like the rest of the data folder.
#[cfg(unix)]
#[test]
fn the_exposed_names_are_kept_private() {
    use std::os::unix::fs::PermissionsExt;

    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let web = sockets.path().join("web.sock");
    let mut noos = Noos::new();
    stdout_of(&mut noos, &["expose", "web", web.to_str().unwrap()]);

    let mode = std::fs::metadata(noos.config().exposed_path())
        .expect("the exposed names are kept")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "mode {mode:o}");
}

/// `noos leave` and `noos join` don't change the exposed names.
#[cfg(unix)]
#[test]
fn leaving_and_joining_keep_the_exposed_names() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let web = sockets.path().join("web.sock");
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = joined_node(&dir, &inviter);
    stdout_of(&mut noos, &["expose", "web", web.to_str().unwrap()]);

    stdout_of(&mut noos, &["leave"]);
    assert_eq!(
        stdout_of(&mut noos, &["exposed"]),
        listing(&[("web", &web)])
    );

    let other = Inviter::spawn();
    stdout_of(&mut noos, &["join", &other.invite().to_string()]);
    assert_eq!(
        stdout_of(&mut noos, &["exposed"]),
        listing(&[("web", &web)])
    );
}

/// On Windows, `noos expose` fails before it does anything: there are no Unix sockets to offer.
#[cfg(windows)]
#[test]
fn exposing_is_refused_on_windows() {
    let mut noos = Noos::new();

    fails_with(
        &mut noos,
        &["expose", "web", r"C:\web.sock"],
        "noos: Unix sockets are not supported on Windows\n",
    );

    assert!(
        !crate::common::node_running(noos.config()),
        "it started no node"
    );
    assert_eq!(stdout_of(&mut noos, &["exposed"]), "", "nothing is exposed");
}

/// On Windows, `noos forward` fails before it does anything, too.
#[cfg(windows)]
#[test]
fn forwarding_is_refused_on_windows() {
    let sockets = tempfile::tempdir().expect("a folder for the socket");
    let path = sockets.path().join("web.sock");
    let mut noos = Noos::new();
    let target = format!("{}:web", crate::common::STRANGER_HEX);

    fails_with(
        &mut noos,
        &["forward", &target, path.to_str().unwrap()],
        "noos: Unix sockets are not supported on Windows\n",
    );

    assert!(!path.exists(), "it created nothing at the path");
    assert!(
        !crate::common::node_running(noos.config()),
        "it started no node"
    );
}
