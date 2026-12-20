#[cfg(unix)]
use std::path::PathBuf;

#[cfg(unix)]
use tempfile::TempDir;

#[cfg(unix)]
use crate::common::{Inviter, joined_node};
use crate::common::{Noos, fails_with, stdout_of};

#[cfg(unix)]
fn listing(entries: &[(&str, &std::path::Path)]) -> String {
    let shown: Vec<(&str, std::path::Display)> = entries
        .iter()
        .map(|(name, path)| (*name, path.display()))
        .collect();
    crate::common::listing_of(&shown)
}

#[test]
fn exposed_prints_nothing_when_nothing_is_exposed() {
    let mut noos = Noos::new();

    assert_eq!(stdout_of(&mut noos, &["exposed"]), "");
}

#[test]
fn unexposing_a_name_that_is_not_exposed_fails() {
    let mut noos = Noos::new();

    fails_with(
        &mut noos,
        &["unexpose", "web"],
        "noos: web is not exposed\n",
    );
}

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
            crate::common::assert_clap_refuses(
                &output,
                &format!("`noos {args:?}`"),
                "error: invalid value",
            );
            assert_eq!(output.stdout, b"");
        }
    }
}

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

#[cfg(unix)]
#[test]
fn a_relative_path_is_kept_absolute() {
    let cwd = tempfile::tempdir().expect("a directory to run in");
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

#[cfg(unix)]
#[test]
fn a_path_inside_the_data_folder_is_refused() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let outside = sockets.path().join("web.sock");
    let mut noos = Noos::new();
    stdout_of(&mut noos, &["expose", "web", outside.to_str().unwrap()]);
    let data_dir = noos.config().data_dir.clone();

    let inside = [
        noos.config().socket_path.clone(),
        data_dir.join("web.sock"),
        data_dir.join("deeper/web.sock"),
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

#[cfg(unix)]
fn exposing_web() -> (TempDir, PathBuf, Noos) {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let web = sockets.path().join("web.sock");
    let mut noos = Noos::new();
    stdout_of(&mut noos, &["expose", "web", web.to_str().unwrap()]);
    (sockets, web, noos)
}

#[cfg(unix)]
#[test]
fn exposed_names_survive_a_restart() {
    let (_sockets, web, mut noos) = exposing_web();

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

#[cfg(unix)]
#[test]
fn the_exposed_names_are_kept_private() {
    use std::os::unix::fs::PermissionsExt;

    let (_sockets, _web, noos) = exposing_web();

    let mode = std::fs::metadata(noos.config().exposed_path())
        .expect("the exposed names are kept")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "mode {mode:o}");
}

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
