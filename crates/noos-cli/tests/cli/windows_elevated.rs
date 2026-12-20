//! A node started from an elevated shell on Windows runs without administrator rights, and so do
//! the commands members run on it: `whoami /groups`, run on it with `noos run`, shows neither the
//! Administrators group enabled nor a high, or system, integrity level. That holds for a node in
//! the foreground, `noos start --foreground`, and for one in the background, started by `noos
//! start` or by any command that starts the node. A foreground node started so still logs and
//! stops on Ctrl+C, Ctrl+Break and its console closing, and on `noos stop`.
//!
//! An elevated shell is this test process, run as an administrator, as CI's Windows runners are.
//! Run by a standard user, the tests that need one say so on stderr and check nothing, except on
//! CI, where they fail instead: see [`can_administer`].
//!
//! A shell that isn't elevated behaves as on `main`. As an administrator, the tests make one with
//! `noos_sys::basic_user`, which starts a program with a basic user's rights, as Windows'
//! `runas /trustlevel:0x20000` does: it runs a batch file that sets the node's variables and runs
//! `noos`. As a standard user, the test process is one already.

use std::{
    path::{Path, PathBuf},
    process::{Child, Stdio},
    time::{Duration, Instant},
};

use noos_sys::testing::elevated;

use crate::{
    common::{Noos, node_id, node_running, wait_for_client},
    log_lifecycle::{assert_started, assert_stopped, lines, log, now, wait_for_lines},
    windows::{
        PseudoconsoleNode, can_administer, exits_0, foreground_in_own_console, run_helper,
        wait_for_stopped_line,
    },
};

/// The Administrators group's SID, as `whoami /groups /fo csv` shows it.
const ADMINISTRATORS: &str = "\"S-1-5-32-544\"";

/// The integrity levels of an elevated process, as `whoami /groups /fo csv` shows them: high,
/// and system.
const ELEVATED_LEVELS: [&str; 2] = ["\"S-1-16-12288\"", "\"S-1-16-16384\""];

/// The Users group's SID, which every account's token has.
const USERS: &str = "\"S-1-5-32-545\"";

/// How long a test waits for something to happen after the command that causes it.
const WAIT: Duration = Duration::from_secs(10);

/// What `noos <args>` on `run` printed, having exited 0 and said nothing on stderr.
#[track_caller]
fn stdout_of(run: &mut Noos, args: &[&str]) -> String {
    let output = run.reset_args().args(args).output().expect("run noos");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "`noos {}` failed: {stderr}",
        args.join(" ")
    );
    assert_eq!(stderr, "", "`noos {}` said", args.join(" "));
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

/// The groups `whoami /groups /fo csv` shows for a command a member runs on `this`'s node with
/// `noos run`, one line each: the node runs it as itself, so they are the node's own. The member
/// is a node of its own, which joins `this`'s network, and which `this` accepts runs from.
#[track_caller]
fn groups_of_the_node(this: &mut Noos) -> Vec<String> {
    let mut member = Noos::new();
    let invite = stdout_of(this, &["invite"]);
    stdout_of(&mut member, &["join", invite.trim()]);
    let member_id = node_id(member.config()).to_string();
    stdout_of(this, &["accept-runs", "add", &member_id]);

    let this_id = node_id(this.config()).to_string();
    let args = ["run", &this_id, "--", "whoami", "/groups", "/fo", "csv"];
    let deadline = Instant::now() + WAIT;
    loop {
        let output = member
            .reset_args()
            .args(args)
            .output()
            .expect("run noos run");
        if output.status.success() {
            return String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_owned)
                .collect();
        }
        assert!(
            Instant::now() < deadline,
            "`noos {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Expect `groups`, as [`groups_of_the_node`] gives them, to have no administrator rights: the
/// Administrators group, if it is there at all, isn't enabled, and the integrity level isn't high
/// or system.
#[track_caller]
fn no_administrator_rights(groups: &[String], what: &str) {
    let shown = groups.join("\n");
    assert!(
        groups.iter().any(|line| line.contains(USERS)),
        "{what}: `whoami /groups` shows the node's groups, Users among them:\n{shown}"
    );
    for line in groups.iter().filter(|line| line.contains(ADMINISTRATORS)) {
        assert!(
            !line.contains("Enabled group"),
            "{what}: the node has the Administrators group enabled: {line}"
        );
    }
    for line in groups {
        assert!(
            !ELEVATED_LEVELS.iter().any(|level| line.contains(level)),
            "{what}: the node runs at a high integrity level: {line}"
        );
    }
}

/// Run `noos stop` for `this`'s node, which works and prints nothing.
#[track_caller]
fn stop(this: &mut Noos) {
    assert_eq!(stdout_of(this, &["stop"]), "", "`noos stop` printed");
}

/// `noos start --foreground` from an elevated shell runs the node without administrator rights:
/// a command a member runs on it shows no enabled Administrators group and no high integrity
/// level. `noos stop` stops it, and it exits 0.
#[test]
fn an_elevated_foreground_node_runs_members_commands_without_administrator_rights() {
    if !can_administer("starting a node from an elevated shell") {
        return;
    }
    let mut this = Noos::new();
    let mut node = foreground_in_own_console(&mut this);

    let groups = groups_of_the_node(&mut this);

    no_administrator_rights(&groups, "`noos start --foreground`");
    stop(&mut this);
    exits_0(&mut node);
    assert!(!node_running(this.config()), "the node stopped");
}

/// `noos start` from an elevated shell starts the node in the background without administrator
/// rights.
#[test]
fn an_elevated_background_start_runs_members_commands_without_administrator_rights() {
    if !can_administer("starting a node from an elevated shell") {
        return;
    }
    let mut this = Noos::new();
    assert_eq!(stdout_of(&mut this, &["start"]), "", "`noos start` printed");
    assert!(node_running(this.config()), "`noos start` started the node");

    let groups = groups_of_the_node(&mut this);

    no_administrator_rights(&groups, "`noos start`");
}

/// Any other command that starts the node from an elevated shell, here `noos invite`, starts it
/// without administrator rights too.
#[test]
fn a_node_an_elevated_command_starts_runs_members_commands_without_administrator_rights() {
    if !can_administer("starting a node from an elevated shell") {
        return;
    }
    let mut this = Noos::new();
    assert!(!node_running(this.config()), "no node runs yet");

    // Its first command is `noos invite`, which starts the node.
    let groups = groups_of_the_node(&mut this);

    no_administrator_rights(&groups, "`noos invite`");
}

/// Ctrl+C in its console stops a foreground node started from an elevated shell, which logs it
/// as `Ctrl+C`; `noos start --foreground` exits 0.
#[test]
fn ctrl_c_is_logged_for_an_elevated_foreground_node() {
    if !can_administer("starting a node from an elevated shell") {
        return;
    }
    let mut this = Noos::new();
    let from = now();
    let mut node = foreground_in_own_console(&mut this);

    let stopping = now();
    assert_eq!(run_helper("press-ctrl-c", node.id()), 0, "press Ctrl+C");
    exits_0(&mut node);
    let to = now();

    let text = log(this.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "Ctrl+C", stopping, to);
}

/// Ctrl+Break in its console stops a foreground node started from an elevated shell, which logs it
/// as `Ctrl+Break`; `noos start --foreground` exits 0. The key is typed as in
/// `windows::ctrl_break_is_logged_for_a_foreground_node`.
#[test]
fn ctrl_break_is_logged_for_an_elevated_foreground_node() {
    if !can_administer("starting a node from an elevated shell") {
        return;
    }
    let mut this = Noos::new();
    let from = now();
    let mut node = PseudoconsoleNode::start(&mut this);

    let stopping = now();
    node.type_keys(b"\x1b[3;70;0;1;8;1_\x1b[3;70;0;0;8;1_");
    let text = wait_for_stopped_line(this.config(), &mut *node.node);
    let to = now();

    let deadline = Instant::now() + WAIT;
    let status = loop {
        if let Some(status) = portable_pty::Child::try_wait(&mut *node.node).expect("poll") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    node.end();

    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "Ctrl+Break", stopping, to);
    let status = status.expect("`noos start --foreground` exits within 10 seconds of Ctrl+Break");
    assert_eq!(status.exit_code(), 0, "it exits 0");
}

/// Closing its console stops a foreground node started from an elevated shell, which logs it as
/// `the console closing` once it has shut down.
#[test]
fn a_console_closing_is_logged_for_an_elevated_foreground_node() {
    if !can_administer("starting a node from an elevated shell") {
        return;
    }
    let mut this = Noos::new();
    let from = now();
    let node = PseudoconsoleNode::start(&mut this);

    let stopping = now();
    let mut node = node.close();
    let text = wait_for_stopped_line(this.config(), &mut *node);
    let to = now();
    assert!(
        !node_running(this.config()),
        "the node has shut down: nothing answers on its pipe",
    );
    let _ = portable_pty::ChildKiller::kill(&mut *node);

    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "the console closing", stopping, to);
}

/// `noos stop` stops a foreground node started from an elevated shell, which logs it as `noos
/// stop`; `noos start --foreground` exits 0.
#[test]
fn noos_stop_is_logged_for_an_elevated_foreground_node() {
    if !can_administer("starting a node from an elevated shell") {
        return;
    }
    let mut this = Noos::new();
    let from = now();
    let mut node = foreground_in_own_console(&mut this);

    let stopping = now();
    stop(&mut this);
    exits_0(&mut node);
    let to = now();

    let text = log(this.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "noos stop", stopping, to);
}

// --- A shell that isn't elevated ----------------------------------------------------------------

/// A program in Windows' own `System32`.
fn system32(name: &str) -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    Path::new(&root).join("System32").join(name)
}

/// `noos <args>` for `run`'s node, run from a shell that isn't elevated, and not waited for.
enum Unelevated {
    /// This test process isn't elevated: the command is its own child.
    Child(Child),
    /// It is: the command runs in a batch file, which `noos_sys::basic_user` started with a basic
    /// user's rights. The folder holds the batch file.
    BasicUser(noos_sys::basic_user::BasicUserChild, tempfile::TempDir),
}

impl Unelevated {
    fn start(run: &Noos, args: &[&str]) -> Unelevated {
        use std::fmt::Write as _;
        let mut command = run.std_command();
        if !elevated() {
            let child = command
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start noos");
            return Unelevated::Child(child);
        }
        let dir = tempfile::tempdir().expect("a folder for the batch file");
        let mut script = String::from("@echo off\r\n");
        for (key, value) in command.get_envs() {
            let key = key.to_string_lossy();
            match value {
                Some(value) => {
                    let _ = write!(script, "set \"{key}={}\"\r\n", value.to_string_lossy());
                }
                None => {
                    let _ = write!(script, "set \"{key}=\"\r\n");
                }
            }
        }
        let _ = write!(
            script,
            "\"{}\" {} < nul > nul 2> nul\r\nexit /b %ERRORLEVEL%\r\n",
            Path::new(command.get_program()).display(),
            args.join(" ")
        );
        let job = dir.path().join("job.cmd");
        std::fs::write(&job, script).expect("write the batch file");
        let child =
            noos_sys::basic_user::spawn(&system32("cmd.exe"), &["/c".as_ref(), job.as_os_str()])
                .expect("start the batch file with a basic user's rights");
        Unelevated::BasicUser(child, dir)
    }

    /// Wait up to 10 seconds for it to exit, and give its exit code.
    fn exit_code(self) -> i32 {
        match self {
            Unelevated::Child(mut child) => {
                let deadline = Instant::now() + WAIT;
                loop {
                    if let Some(status) = child.try_wait().expect("poll noos") {
                        break status.code().expect("an exit code");
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        panic!("noos didn't exit within 10 seconds");
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            Unelevated::BasicUser(mut child, dir) => {
                let (sender, receiver) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let _ = sender.send(child.wait());
                });
                let code = receiver
                    .recv_timeout(WAIT)
                    .expect("noos exits within 10 seconds")
                    .expect("wait for noos");
                drop(dir);
                i32::from_ne_bytes(code.to_ne_bytes())
            }
        }
    }
}

/// From a shell that isn't elevated, `noos start --foreground` runs the node as on `main`: it
/// starts, writes its `started` line, runs what a member asks without administrator rights, and
/// `noos stop` stops it, logged as `noos stop`, with `noos start --foreground` exiting 0.
#[test]
fn a_foreground_node_started_from_a_shell_that_is_not_elevated_runs_as_on_main() {
    let mut this = Noos::new();
    let from = now();
    let node = Unelevated::start(&this, &["start", "--foreground"]);
    wait_for_client(this.config());
    wait_for_lines(this.config(), 1);

    let groups = groups_of_the_node(&mut this);
    no_administrator_rights(&groups, "`noos start --foreground`, not elevated");

    let stopping = now();
    stop(&mut this);
    assert_eq!(node.exit_code(), 0, "`noos start --foreground` exits 0");
    let to = now();
    let text = log(this.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "noos stop", stopping, to);
}

/// From a shell that isn't elevated, `noos start` starts the node in the background as on `main`:
/// it exits 0 once the node answers, and the node runs what a member asks without administrator
/// rights.
#[test]
fn a_background_node_started_from_a_shell_that_is_not_elevated_runs_as_on_main() {
    let mut this = Noos::new();
    let start = Unelevated::start(&this, &["start"]);

    assert_eq!(start.exit_code(), 0, "`noos start` exits 0");
    assert!(node_running(this.config()), "`noos start` started the node");
    let groups = groups_of_the_node(&mut this);
    no_administrator_rights(&groups, "`noos start`, not elevated");
}
