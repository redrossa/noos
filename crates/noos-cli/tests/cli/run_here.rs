//! `noos run --here`: a command run on a member in a copy of the current folder, whose changes
//! are brought back to it.
//!
//! The current folder is a temp folder of the test's own. The command is `noos-test-run` (see
//! `tests/stub/run.rs`), whose steps change the copy and print it with `tree`, as
//! [`tree_lines`] prints a folder here.

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Output, Stdio},
};

use tempfile::TempDir;

use crate::{
    common::{Inviter, LocalNode, Noos, Running, test_run_program, wait_until},
    run::{Pair, RUN_FAILURE, assert_run_failure},
};

#[path = "../stub/tree.rs"]
mod tree;
use tree::{symlink, tree_lines};

/// A folder to run in, with the files `files` gives it: each a path, with `/` between its parts,
/// and its contents. A path ending in `/` is a folder.
fn folder(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("a folder to run in");
    for (path, contents) in files {
        put(dir.path(), path, contents);
    }
    dir
}

/// Write `contents` at `path` under `root`, or make a folder there for a path ending in `/`.
fn put(root: &Path, path: &str, contents: &str) {
    let at = root.join(path);
    if path.ends_with('/') {
        std::fs::create_dir_all(&at).expect("a folder");
    } else {
        if let Some(parent) = at.parent() {
            std::fs::create_dir_all(parent).expect("a folder");
        }
        std::fs::write(&at, contents).expect("a file");
    }
}

/// The contents of the file at `path` under `root`, or `None` when nothing is there.
fn read(root: &Path, path: &str) -> Option<String> {
    std::fs::read_to_string(root.join(path)).ok()
}

/// `root` as `noos run` shows it: absolute, as the system reports the folder a command runs in.
fn shown(root: &Path) -> PathBuf {
    if cfg!(windows) {
        root.to_path_buf()
    } else {
        root.canonicalize().expect("a folder")
    }
}

/// Set the mode of `path`, in octal.
#[cfg(unix)]
fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("set a mode");
}

impl Pair {
    /// `noos run <there> --here -- noos-test-run <steps>` on `here`, in `dir`, ready to run.
    fn here_command(&mut self, dir: &Path, steps: &[&str]) -> &mut Noos {
        let there = self.there_id.to_string();
        self.here
            .current_dir(dir)
            .reset_args()
            .args(["run", &there, "--here", "--"])
            .arg(test_run_program())
            .args(steps)
    }

    /// Run `noos-test-run <steps>` on `there` in a copy of `dir`, and wait for it.
    fn run_here(&mut self, dir: &Path, steps: &[&str]) -> Output {
        self.here_command(dir, steps)
            .output()
            .expect("run noos run --here")
    }

    /// The ID of the last run `there` started, as its `runs.log` has it.
    fn last_run_id(&self) -> String {
        self.there_log()
            .iter()
            .rev()
            .find(|line| line.split(' ').nth(2) == Some("started"))
            .and_then(|line| line.split(' ').nth(3))
            .expect("a started run")
            .to_owned()
    }
}

/// The lines of `output`'s stdout.
fn stdout_lines(output: &Output) -> Vec<String> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Expect `output` to be a command's exit with `code`, nothing said on stderr.
fn assert_exited(output: &Output, code: i32) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{stderr}");
    assert!(output.stderr.is_empty(), "said nothing: {stderr}");
}

/// Whether `a` and `b` are the same folder.
fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Start `steps` in a copy of `dir`, which print `ready` once they have changed the copy, and wait
/// for that.
fn start_ready(pair: &mut Pair, dir: &Path, steps: &[&str]) -> Running {
    let mut running = pair.here_command(dir, steps).spawn();
    assert_eq!(running.stdout_line(), "ready");
    running
}

/// The command runs as `noos run` runs it, with its output, input and exit code passed through,
/// except in a copy of the current folder, which is neither that folder nor the member's home.
#[test]
fn here_runs_the_command_in_a_copy_of_the_current_folder() {
    let mut pair = Pair::start();
    let dir = folder(&[("a.txt", "alpha"), ("sub/b.txt", "beta")]);

    let mut child = pair
        .here_command(
            dir.path(),
            &["cwd", "tree", "cat", "err", "oops", "exit", "3"],
        )
        .std_command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start noos run --here");
    let mut stdin = child.stdin.take().expect("piped stdin");
    stdin.write_all(b"typed in\n").expect("write stdin");
    drop(stdin);
    let output = child.wait_with_output().expect("wait for noos run");

    assert_eq!(output.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&output.stderr), "oops\n");
    let lines = stdout_lines(&output);
    let cwd = Path::new(&lines[0]);
    assert!(!same_dir(cwd, dir.path()), "ran in a copy, not the folder");
    assert!(!same_dir(cwd, pair.there_home.path()), "not in the home");
    let mut expected = tree_lines(dir.path());
    expected.push("typed in".to_owned());
    assert_eq!(lines[1..], expected[..]);
}

/// The copy holds every file, folder and link, with their contents, the executable bit of files
/// and the targets of links unchanged.
#[test]
fn the_copy_holds_every_file_folder_and_link_unchanged() {
    let mut pair = Pair::start();
    let dir = folder(&[
        ("a.txt", "alpha"),
        ("empty", ""),
        ("with space.txt", "two words\nand a line"),
        ("nöde", "ünïcödé"),
        ("empty-folder/", ""),
        ("sub/deep/note", "deep"),
        ("sub/b.txt", "beta"),
    ]);
    std::fs::write(dir.path().join("binary"), [0u8, 1, 2, 0xff, 0xfe, b'\n'])
        .expect("a binary file");
    let big: String = (0..200_000)
        .map(|i| char::from(b'a' + u8::try_from(i % 26).expect("a letter")))
        .collect();
    put(dir.path(), "sub/big.txt", &big);
    #[cfg(unix)]
    {
        put(dir.path(), "run.sh", "#!/bin/sh\n");
        chmod(&dir.path().join("run.sh"), 0o755);
        put(dir.path(), "owner-only", "x");
        chmod(&dir.path().join("owner-only"), 0o744);
    }
    // Links, where the system lets this user make them: Windows may not.
    let links = [
        ("a.txt", "link"),
        ("sub", "folder-link"),
        ("nowhere", "dangling"),
        ("../a.txt", "sub/up"),
    ];
    for (target, path) in links {
        let made = symlink(Path::new(target), &dir.path().join(path));
        if !cfg!(windows) {
            made.expect("make a link");
        }
    }

    let output = pair.run_here(dir.path(), &["tree"]);

    assert_exited(&output, 0);
    assert_eq!(stdout_lines(&output), tree_lines(dir.path()));
}

/// The copy leaves out what `.noosignore` matches, with `.gitignore`'s pattern syntax.
#[test]
fn the_copy_leaves_out_what_noosignore_matches() {
    let mut pair = Pair::start();
    let ignore = "# a comment\n*.log\n!keep.log\nbuild/\n/rooted.txt\n**/deep/secret\n";
    let dir = folder(&[
        (".noosignore", ignore),
        ("a.log", "ignored"),
        ("keep.log", "kept"),
        ("build/out.o", "ignored"),
        ("sub/build/x", "ignored"),
        ("rooted.txt", "ignored"),
        ("sub/rooted.txt", "kept"),
        ("sub/deep/secret", "ignored"),
        ("sub/deep/other", "kept"),
        ("src/main.rs", "kept"),
    ]);

    let output = pair.run_here(dir.path(), &["tree"]);

    assert_exited(&output, 0);
    let expected: Vec<String> = [
        r"file .noosignore - # a comment\n*.log\n!keep.log\nbuild/\n/rooted.txt\n**/deep/secret\n",
        "file keep.log - kept",
        "dir src",
        "file src/main.rs - kept",
        "dir sub",
        "dir sub/deep",
        "file sub/deep/other - kept",
        "file sub/rooted.txt - kept",
    ]
    .iter()
    .map(std::string::ToString::to_string)
    .collect();
    assert_eq!(stdout_lines(&output), expected);
}

/// Every file, folder and link the command creates, changes or deletes in the copy is created,
/// changed or deleted the same way in the current folder, before `noos run` exits with the
/// command's exit code. Nothing else changes.
#[test]
fn the_commands_changes_are_brought_back() {
    let mut pair = Pair::start();
    let dir = folder(&[
        ("changed.txt", "old"),
        ("deleted.txt", "doomed"),
        ("gone/inner.txt", "doomed too"),
        ("kind", "a file, then a folder"),
        ("folder-then-file/inner", "x"),
        ("same.txt", "untouched"),
        ("sub/edited.txt", "old"),
    ]);
    let same = dir.path().join("same.txt");
    let modified = std::fs::metadata(&same)
        .and_then(|meta| meta.modified())
        .expect("a time");
    let mut steps = vec![
        "write",
        "changed.txt",
        "new",
        "remove",
        "deleted.txt",
        "remove",
        "gone",
        "write",
        "created.txt",
        "fresh",
        "mkdir",
        "newdir",
        "write",
        "newdir/inner.txt",
        "made",
        "mkdir",
        "newdir/empty",
        "remove",
        "kind",
        "mkdir",
        "kind",
        "write",
        "kind/x",
        "y",
        "remove",
        "folder-then-file",
        "write",
        "folder-then-file",
        "now a file",
        "write",
        "sub/edited.txt",
        "new",
    ];
    #[cfg(unix)]
    {
        put(dir.path(), "exec.sh", "#!/bin/sh\n");
        put(dir.path(), "unexec.sh", "#!/bin/sh\n");
        chmod(&dir.path().join("unexec.sh"), 0o755);
        symlink(Path::new("changed.txt"), &dir.path().join("retarget")).expect("a link");
        steps.extend([
            "chmod",
            "exec.sh",
            "755",
            "chmod",
            "unexec.sh",
            "644",
            "remove",
            "retarget",
            "link",
            "created.txt",
            "retarget",
            "link",
            "same.txt",
            "newlink",
        ]);
    }
    steps.extend(["tree", "exit", "3"]);

    let output = pair.run_here(dir.path(), &steps);

    assert_exited(&output, 3);
    assert_eq!(tree_lines(dir.path()), stdout_lines(&output));
    assert_eq!(read(dir.path(), "changed.txt").as_deref(), Some("new"));
    assert!(!dir.path().join("gone").exists());
    let now = std::fs::metadata(&same)
        .and_then(|meta| meta.modified())
        .expect("a time");
    assert_eq!(now, modified, "an unchanged file is left alone");
}

/// What `.noosignore` matches is neither copied nor brought back, and stays as it was here.
#[test]
fn paths_noosignore_matches_are_not_brought_back() {
    let mut pair = Pair::start();
    let dir = folder(&[
        (".noosignore", "*.log\nbuild/\n"),
        ("app.log", "local log"),
        ("build/keep", "local build"),
    ]);

    let output = pair.run_here(
        dir.path(),
        &[
            "write",
            "app.log",
            "run log",
            "write",
            "other.log",
            "run log",
            "mkdir",
            "build",
            "write",
            "build/new",
            "run build",
            "write",
            "kept.txt",
            "kept",
        ],
    );

    assert_exited(&output, 0);
    assert_eq!(
        tree_lines(dir.path()),
        [
            r"file .noosignore - *.log\nbuild/\n",
            "file app.log - local log",
            "dir build",
            "file build/keep - local build",
            "file kept.txt - kept",
        ]
    );
}

/// A path that was also changed here while the command ran keeps the version here, and the run's
/// version is written beside it, with a notice on stderr for each. A path both sides changed the
/// same way, and one the command deleted that was changed here, keep the version here with no
/// notice; one deleted here that the command changed is a notice too. `noos run` still exits with
/// the command's exit code, and its stdout is the command's.
#[test]
fn a_path_changed_here_too_keeps_its_local_version() {
    let mut pair = Pair::start();
    let dir = folder(&[
        ("both.txt", "base"),
        ("same.txt", "base"),
        ("deleted-here.txt", "base"),
        ("deleted-there.txt", "base"),
        ("untouched.txt", "base"),
    ]);
    let go = pair.there_home.path().join("go");
    let go_arg = go.display().to_string();

    let mut running = start_ready(
        &mut pair,
        dir.path(),
        &[
            "write",
            "both.txt",
            "run",
            "write",
            "same.txt",
            "same",
            "write",
            "deleted-here.txt",
            "run",
            "remove",
            "deleted-there.txt",
            "write",
            "fresh.txt",
            "run",
            "write",
            "run-only.txt",
            "run",
            "out",
            "ready",
            "wait",
            &go_arg,
            "exit",
            "3",
        ],
    );
    put(dir.path(), "both.txt", "local");
    put(dir.path(), "same.txt", "same");
    std::fs::remove_file(dir.path().join("deleted-here.txt")).expect("delete a file");
    put(dir.path(), "deleted-there.txt", "local");
    put(dir.path(), "fresh.txt", "local");
    std::fs::write(&go, "").expect("let the command end");

    assert_eq!(running.wait().code(), Some(3));
    assert_eq!(running.stdout_text(), "", "nothing more on stdout");
    let run = pair.last_run_id();
    let root = shown(dir.path());
    let notice = |name: &str| {
        let path = root.join(name);
        format!(
            "noos: kept your {}; the run's version is at {}.noos-{run}\n",
            path.display(),
            path.display()
        )
    };
    assert_eq!(
        running.stderr_text(),
        [
            notice("both.txt"),
            notice("deleted-here.txt"),
            notice("fresh.txt"),
        ]
        .concat()
    );
    let beside = |name: &str| format!("{name}.noos-{run}");
    let path = dir.path();
    assert_eq!(read(path, "both.txt").as_deref(), Some("local"));
    assert_eq!(read(path, &beside("both.txt")).as_deref(), Some("run"));
    assert_eq!(read(path, "same.txt").as_deref(), Some("same"));
    assert_eq!(read(path, &beside("same.txt")), None);
    assert_eq!(read(path, "deleted-here.txt"), None);
    assert_eq!(
        read(path, &beside("deleted-here.txt")).as_deref(),
        Some("run")
    );
    assert_eq!(read(path, "deleted-there.txt").as_deref(), Some("local"));
    assert_eq!(read(path, &beside("deleted-there.txt")), None);
    assert_eq!(read(path, "fresh.txt").as_deref(), Some("local"));
    assert_eq!(read(path, &beside("fresh.txt")).as_deref(), Some("run"));
    assert_eq!(read(path, "run-only.txt").as_deref(), Some("run"));
    assert_eq!(read(path, "untouched.txt").as_deref(), Some("base"));
}

/// On Ctrl+C or SIGTERM, `noos run` stops the command and still brings its changes back before it
/// exits 130 or 143.
#[cfg(unix)]
#[test]
fn a_signal_stops_the_command_and_brings_its_changes_back() {
    for (signal, code) in [("INT", 130), ("TERM", 143)] {
        let mut pair = Pair::start();
        let dir = folder(&[("changed.txt", "old")]);
        let mut running = start_ready(
            &mut pair,
            dir.path(),
            &[
                "write",
                "made.txt",
                "made",
                "write",
                "changed.txt",
                "new",
                "out",
                "ready",
                "sleep",
                "60",
            ],
        );

        running.signal(signal);

        assert_eq!(running.wait().code(), Some(code), "SIG{signal}");
        assert_eq!(running.stderr_text(), "", "SIG{signal}: said nothing");
        assert_eq!(read(dir.path(), "made.txt").as_deref(), Some("made"));
        assert_eq!(read(dir.path(), "changed.txt").as_deref(), Some("new"));
    }
}

/// When the connection to the member is lost, nothing is brought back, and `noos run` says so and
/// exits 255.
#[test]
fn a_lost_connection_brings_nothing_back() {
    let mut pair = Pair::start();
    let dir = folder(&[("changed.txt", "old")]);
    let before = tree_lines(dir.path());
    let mut running = start_ready(
        &mut pair,
        dir.path(),
        &[
            "write",
            "made.txt",
            "made",
            "write",
            "changed.txt",
            "new",
            "out",
            "ready",
            "sleep",
            "60",
        ],
    );

    pair.there.reset_args().arg("stop").assert().success();

    assert_eq!(running.wait().code(), Some(RUN_FAILURE));
    assert_eq!(
        running.stderr_text(),
        format!(
            "noos: lost the connection to {}; the command was stopped and its changes were not \
             brought back\n",
            pair.there_id
        )
    );
    assert_eq!(tree_lines(dir.path()), before);
}

/// A folder or file that can't be read is not copied, the first by path naming it, and the
/// command doesn't start.
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_read_is_not_copied() {
    let mut pair = Pair::start();
    let dir = folder(&[
        ("z/inner", "x"),
        ("b.txt", "x"),
        ("c/", ""),
        ("a.txt", "ok"),
    ]);
    for path in ["z", "b.txt", "c"] {
        chmod(&dir.path().join(path), 0o000);
    }
    let pid_file = pair.there_home.path().join("pid");
    let pid = pid_file.display().to_string();

    let output = pair.run_here(dir.path(), &["pid", &pid]);

    for path in ["z", "c"] {
        chmod(&dir.path().join(path), 0o755);
    }
    chmod(&dir.path().join("b.txt"), 0o644);
    let first = shown(dir.path()).join("b.txt");
    assert_run_failure(&output, &format!("could not copy {}", first.display()));
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(!pid_file.exists(), "the command never ran");
}

/// A folder that can't be written to, so its changes couldn't be brought back, is not copied
/// either, and the command doesn't start.
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_written_is_not_copied() {
    let mut pair = Pair::start();
    let pid_file = pair.there_home.path().join("pid");
    let pid = pid_file.display().to_string();

    for locked in [".", "sub"] {
        let dir = folder(&[("sub/inner", "x"), ("a.txt", "ok")]);
        let at = dir.path().join(locked);
        chmod(&at, 0o555);

        let output = pair.run_here(dir.path(), &["pid", &pid]);

        chmod(&at, 0o755);
        let path = if locked == "." {
            shown(dir.path())
        } else {
            shown(dir.path()).join(locked)
        };
        assert_run_failure(&output, &format!("could not copy {}", path.display()));
        assert!(!pid_file.exists(), "the command never ran");
    }
}

/// The copy is kept in a folder only the member's user can read, and is deleted once the changes
/// are brought back.
#[test]
fn the_copy_is_private_and_deleted_after_the_run() {
    let mut pair = Pair::start();
    let dir = folder(&[("a.txt", "alpha")]);

    let output = pair.run_here(dir.path(), &["cwd", "mode"]);

    assert_exited(&output, 0);
    let lines = stdout_lines(&output);
    let copy = PathBuf::from(&lines[0]);
    if cfg!(unix) {
        assert_eq!(lines[1], "700", "only the member's user can read it");
    }
    wait_until("the copy to be deleted", || !copy.exists());
}

/// A run that fails, here because the member's node stops, deletes its copy too.
#[test]
fn the_copy_is_deleted_when_the_run_fails() {
    let mut pair = Pair::start();
    let dir = folder(&[("a.txt", "alpha")]);
    let mut running = pair
        .here_command(dir.path(), &["cwd", "out", "ready", "sleep", "60"])
        .spawn();
    let copy = PathBuf::from(running.stdout_line());
    assert_eq!(running.stdout_line(), "ready");
    assert!(copy.is_dir(), "the command runs in {}", copy.display());

    pair.there.reset_args().arg("stop").assert().success();

    assert_eq!(running.wait().code(), Some(RUN_FAILURE));
    wait_until("the copy to be deleted", || !copy.exists());
}

/// A change that can't be written back into the current folder after the run stops there: `noos
/// run` names it and exits 255, having brought back the changes before it, by path, and none
/// after.
#[cfg(unix)]
#[test]
fn a_change_that_cannot_be_written_back_is_reported() {
    let mut pair = Pair::start();
    let dir = folder(&[("sub/old.txt", "x")]);
    let go = pair.there_home.path().join("go");
    let go_arg = go.display().to_string();
    let mut running = start_ready(
        &mut pair,
        dir.path(),
        &[
            "write",
            "a.txt",
            "before",
            "write",
            "sub/new.txt",
            "new",
            "write",
            "z.txt",
            "after",
            "out",
            "ready",
            "wait",
            &go_arg,
        ],
    );
    chmod(&dir.path().join("sub"), 0o555);
    std::fs::write(&go, "").expect("let the command end");

    let code = running.wait().code();
    chmod(&dir.path().join("sub"), 0o755);
    assert_eq!(code, Some(RUN_FAILURE));
    let failed = shown(dir.path()).join("sub/new.txt");
    assert_eq!(
        running.stderr_text(),
        format!(
            "noos: could not bring back {}; the changes after it were not brought back either\n",
            failed.display()
        )
    );
    assert_eq!(read(dir.path(), "a.txt").as_deref(), Some("before"));
    assert_eq!(read(dir.path(), "z.txt"), None);
}

/// A member on a release from before `noos run --here`, such as 0.1.12, which has no `noos run`,
/// refuses it as it refuses `noos run`.
#[test]
fn a_member_on_an_older_release_does_not_accept_here() {
    for post_quantum in [false, true] {
        let inviter = Inviter::spawn_with(|config| {
            config.withhold(noos_node::Shared::Runs);
            config.post_quantum = post_quantum;
        });
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let node = LocalNode::in_dir(&home);
        node.join(&inviter);
        let dir = folder(&[("a.txt", "alpha")]);

        let output = Noos::in_dir(&home)
            .current_dir(dir.path())
            .args(["run", "--here", &inviter.id().to_string(), "--"])
            .arg(test_run_program())
            .output()
            .expect("run noos run");

        assert_run_failure(
            &output,
            &format!("{} does not accept noos run from this node", inviter.id()),
        );
        assert_eq!(tree_lines(dir.path()), ["file a.txt - alpha"]);
    }
}
