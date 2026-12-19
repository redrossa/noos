//! What only Windows has: `%LOCALAPPDATA%`, Windows paths, consoles, `taskkill`, Windows
//! Firewall, and other accounts on the same PC.
//!
//! Every other module runs here too, which is what holds each command to the output, errors
//! and exit codes it has on Linux. These are the Windows-only cases on top of that.
//!
//! The firewall and account tests change the machine: they add a firewall rule and a local
//! user, and remove them again when they finish, so they need an administrator, which the Gate
//! workflow's Windows runner is. Run by a standard user, they say so on stderr and check
//! nothing, except on CI (`CI` set, as GitHub Actions sets it), where they fail instead, so
//! the Gate workflow's run is the one that proves them.
//!
//! A console can only be driven from a process attached to it, and the test process is
//! attached to its own. So the tests that press Ctrl+C in a node's console, close a console, or
//! ask whether a node has one at all run this test binary again, with no console of its own, as
//! [`console_helper`], and have it attach to the console they mean.

use std::{
    fs::File,
    io,
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, Command as StdCommand, Stdio},
    time::{Duration, Instant},
};

use noos_node::{Config, ENV_HOME};
use noos_sys::testing::{
    LoggedOnUser, attach_console, elevated, pipe_server_pid, terminate, visible_windows,
    wait_for_exit,
};
use windows_sys::Win32::{
    Foundation::ERROR_INVALID_HANDLE,
    System::Threading::{CREATE_NEW_CONSOLE, DETACHED_PROCESS},
};

use crate::common::{
    Inviter, Noos, SAMPLE_INVITE, STRANGER_HEX, StderrFile, listed, network, node_id, node_running,
    noos, wait_for_client, wait_until,
};

/// The variable [`console_helper`] reads its job from: `<action> <pid>`.
const HELPER_JOB: &str = "NOOS_CLI_TEST_CONSOLE_HELPER";

/// What [`console_helper`] exits with when the process it was pointed at has no console.
const NO_CONSOLE: i32 = 11;

/// What it exits with when that process has one.
const HAS_CONSOLE: i32 = 10;

/// The message every command that needs a data directory prints without one.
const NO_DATA_DIR: &str = "noos: no data directory: set NOOS_HOME, or LOCALAPPDATA for a default\n";

/// Not a test of its own: the process [`run_helper`] starts, which does one thing to another
/// process's console and exits. Run with the rest of the tests, it has no job and does nothing.
///
/// It has to be a process of its own because a process is attached to at most one console, and
/// the tests' own process already is.
#[test]
fn console_helper() {
    let Ok(job) = std::env::var(HELPER_JOB) else {
        return;
    };
    let (action, pid) = job.split_once(' ').expect("a job is `<action> <pid>`");
    let pid: u32 = pid.parse().expect("a process ID");

    let console = attach_console(pid);
    match action {
        "has-console" => match console {
            Ok(console) => {
                drop(console);
                std::process::exit(HAS_CONSOLE);
            }
            Err(err) if err.raw_os_error() == Some(ERROR_INVALID_HANDLE as i32) => {
                std::process::exit(NO_CONSOLE);
            }
            Err(err) => panic!("could not attach to {pid}'s console: {err}"),
        },
        "press-ctrl-c" => {
            let console = console.unwrap_or_else(|err| panic!("attach to {pid}'s console: {err}"));
            // Ctrl+C reaches every process on a console, this one included, which ignores it.
            let pressed = console.press_ctrl_c();
            drop(console);
            pressed.unwrap_or_else(|err| panic!("press Ctrl+C: {err}"));
            std::process::exit(0);
        }
        "close-console" => {
            let console = console.unwrap_or_else(|err| panic!("attach to {pid}'s console: {err}"));
            // What clicking the window's close button sends it.
            let closed = console.close_window();
            drop(console);
            closed.unwrap_or_else(|err| panic!("close {pid}'s console: {err}"));
            std::process::exit(0);
        }
        other => panic!("no such job {other:?}"),
    }
}

/// Run [`console_helper`] with no console of its own, to do `action` to `pid`'s console, and
/// return its exit code.
fn run_helper(action: &str, pid: u32) -> i32 {
    let output = StdCommand::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", "windows::console_helper", "--nocapture"])
        .env(HELPER_JOB, format!("{action} {pid}"))
        .creation_flags(DETACHED_PROCESS)
        .stdin(Stdio::null())
        .output()
        .expect("run the console helper");

    output.status.code().unwrap_or_else(|| {
        panic!(
            "the console helper ended without an exit code: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

/// The ID of the process serving `config`'s node: the server end of its named pipe.
fn node_pid(config: &Config) -> u32 {
    wait_for_client(config);

    let deadline = Instant::now() + Duration::from_secs(10);
    let pipe = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&config.socket_path)
        {
            Ok(pipe) => break pipe,
            // Every instance is busy for a moment; the node makes another one.
            Err(err) if Instant::now() < deadline => {
                let _ = err;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => panic!("open {}: {err}", config.socket_path.display()),
        }
    };

    pipe_server_pid(&pipe).unwrap_or_else(|err| panic!("ask the pipe for its server: {err}"))
}

/// Run a Windows tool and insist it worked.
fn run_ok(program: &str, args: &[&str]) {
    let output = StdCommand::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|err| panic!("run {program}: {err}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// A short random suffix, so names a test creates on the machine cannot clash.
fn suffix() -> String {
    let dir = tempfile::tempdir().expect("a temp dir to name things after");
    let name = dir.path().file_name().expect("a temp dir has a name");
    let mut hex = String::new();
    for byte in name.as_encoded_bytes() {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.chars().rev().take(8).collect()
}

/// Whether a test that needs an administrator can run, saying on stderr why not if it can't.
///
/// On CI it has to: a runner there that is not an administrator fails the test rather than
/// letting it pass without checking anything.
fn can_administer(what: &str) -> bool {
    if elevated() {
        return true;
    }
    let on_ci = std::env::var_os("CI").is_some_and(|value| !value.is_empty());
    assert!(
        !on_ci,
        "{what} takes an administrator, which CI runs these tests as"
    );
    eprintln!("skipped: {what} takes an administrator");
    false
}

/// End process `pid` as `taskkill /F /PID <pid>` does: at once, with no chance to clean up.
///
/// `taskkill` finds the process through WMI, which refuses some accounts, such as a standard
/// user logged on over SSH, so it can't end even a process of their own. On such an account
/// this makes the call `taskkill /F` makes, `TerminateProcess`, which is the same ending. On CI,
/// where `taskkill` works, it has to be `taskkill`.
fn force_kill(pid: u32) {
    let output = StdCommand::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output()
        .expect("run taskkill");
    if output.status.success() {
        return;
    }
    let on_ci = std::env::var_os("CI").is_some_and(|value| !value.is_empty());
    assert!(
        !on_ci,
        "taskkill failed on CI: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    eprintln!(
        "taskkill can't run here ({}), so the node is ended with TerminateProcess",
        String::from_utf8_lossy(&output.stderr).trim(),
    );
    terminate(pid).unwrap_or_else(|err| panic!("end {pid}: {err}"));
}

#[test]
fn messages_show_the_data_dir_as_a_windows_path() {
    let root = tempfile::tempdir().expect("temp dir");
    let data_dir = root.path().join("noos");
    let mut first = Noos::with_data_dir(&data_dir);
    first.arg("start").assert().success();

    // The same folder, written with forward slashes and a trailing one.
    let slashed = format!("{}/", data_dir.display().to_string().replace('\\', "/"));
    let mut second = Noos::with_data_dir(&data_dir);
    second
        .env(ENV_HOME, &slashed)
        .args(["start", "--foreground"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!(
            "noos: a node is already running in {}\n",
            data_dir.display()
        ));
}

#[test]
fn localappdata_is_the_default_data_dir() {
    let local_app_data = tempfile::tempdir().expect("temp LOCALAPPDATA");
    let data_dir = local_app_data.path().join("noos");
    let mut run = Noos::with_data_dir(&data_dir);

    run.env_remove(ENV_HOME)
        .env("LOCALAPPDATA", local_app_data.path())
        .arg("start")
        .assert()
        .success()
        .stdout("")
        .stderr("");

    assert!(
        data_dir.join("secret.key").is_file(),
        "the node keeps its data in {}",
        data_dir.display(),
    );
    assert!(node_running(run.config()), "and answers there");

    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("running\n");
}

#[test]
fn noos_home_overrides_localappdata() {
    let local_app_data = tempfile::tempdir().expect("temp LOCALAPPDATA");
    let mut run = noos();

    run.env("LOCALAPPDATA", local_app_data.path())
        .arg("start")
        .assert()
        .success();

    assert!(
        run.config().secret_key_path().is_file(),
        "the node keeps its data in NOOS_HOME",
    );
    assert!(
        !local_app_data.path().join("noos").exists(),
        "and nothing in LOCALAPPDATA",
    );
}

#[test]
fn every_command_needs_noos_home_or_localappdata() {
    let commands: &[&[&str]] = &[
        &["invite"],
        &["join", SAMPLE_INVITE],
        &["leave"],
        &["net"],
        &["ping", STRANGER_HEX],
        &["resources"],
        &["start"],
        &["start", "--foreground"],
        &["status"],
        &["stop"],
    ];

    for args in commands {
        // Unset, and set to nothing, which counts as unset.
        let mut unset = noos();
        unset
            .env_remove(ENV_HOME)
            .env_remove("LOCALAPPDATA")
            .args(*args)
            .assert()
            .code(1)
            .stdout("")
            .stderr(NO_DATA_DIR);

        let mut empty = noos();
        empty
            .env(ENV_HOME, "")
            .env("LOCALAPPDATA", "")
            .args(*args)
            .assert()
            .code(1)
            .stdout("")
            .stderr(NO_DATA_DIR);
    }
}

/// A Windows node reads none of its hardware yet, so it reports its system and nothing else.
#[test]
fn resources_on_windows_shows_the_system_and_unknown_hardware() {
    let mut run = noos();
    run.arg("start").assert().success();
    let id = node_id(run.config());

    run.reset_args()
        .arg("resources")
        .assert()
        .success()
        .stdout(format!(
            "{id} (self)\n  system  windows unknown\n  cpu     unknown\n  busy    unknown\n\
             \x20 memory  unknown\n  free    unknown\n"
        ))
        .stderr("");
}

/// Nor does it measure its usage: once it has measured, 10 seconds after it starts, busy and
/// free are still unknown.
#[test]
fn resources_on_windows_shows_busy_and_free_unknown_once_measured() {
    let mut run = noos();
    run.arg("start").assert().success();
    let id = node_id(run.config());
    std::thread::sleep(Duration::from_secs(12));

    run.reset_args()
        .arg("resources")
        .assert()
        .success()
        .stdout(format!(
            "{id} (self)\n  system  windows unknown\n  cpu     unknown\n  busy    unknown\n\
             \x20 memory  unknown\n  free    unknown\n"
        ))
        .stderr("");
}

#[test]
fn start_returns_within_five_seconds_and_its_node_owns_no_window() {
    let mut run = noos();

    let started = Instant::now();
    run.arg("start").assert().success().stdout("").stderr("");
    let took = started.elapsed();
    assert!(took < Duration::from_secs(5), "`noos start` took {took:?}");

    let pid = node_pid(run.config());
    assert_eq!(visible_windows(pid), 0, "the node {pid} shows a window");
    assert_eq!(
        run_helper("has-console", pid),
        NO_CONSOLE,
        "the node {pid} has a console, so a console window to show",
    );
}

/// Open a console of its own, as a person's console window is, running `run`'s `noos start` at
/// its prompt and staying open after it.
///
/// The window is the console's, so what `noos start` prints there is out of the test's reach:
/// its stderr goes to `stderr` instead, which shows the log of a node it failed to start.
pub fn start_in_own_console(run: &Noos, stderr: &StderrFile) -> Child {
    let noos = run.std_command();
    let mut shell = StdCommand::new("cmd.exe");
    for (key, value) in noos.get_envs() {
        match value {
            Some(value) => shell.env(key, value),
            None => shell.env_remove(key),
        };
    }
    let program = Path::new(noos.get_program()).display().to_string();
    let err = stderr.path().display().to_string();
    shell
        .raw_arg(format!("/k \"\"{program}\" start 2>> \"{err}\"\""))
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .expect("open a console running `noos start`")
}

#[test]
fn a_node_outlives_the_console_that_started_it() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let run = Noos::in_dir(&dir);
    let stderr = StderrFile::new();
    let mut console = start_in_own_console(&run, &stderr);

    wait_until("the node `noos start` started", || {
        node_running(run.config())
    });
    let id = node_id(run.config());

    run_helper("close-console", console.id());
    assert!(
        wait_for_exit(console.id(), Duration::from_secs(10)),
        "the console closed",
    );
    let _ = console.wait();

    let mut status = Noos::in_dir(&dir);
    status
        .arg("status")
        .assert()
        .success()
        .stdout("running\n")
        .stderr("");
    assert_eq!(node_id(run.config()), id, "the same node is still there");
}

#[test]
fn ctrl_c_stops_a_foreground_node_within_two_seconds() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.args(["start", "--foreground"]);

    // Its own console, as in a person's console window, so Ctrl+C there reaches it alone. Its
    // stderr is dropped: a foreground node is the node itself, started by nothing that could
    // fail to start it, so it never says a node failed to start.
    let mut node = run
        .std_command()
        .creation_flags(CREATE_NEW_CONSOLE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start a foreground node");
    wait_for_client(run.config());

    assert_eq!(run_helper("press-ctrl-c", node.id()), 0, "press Ctrl+C");
    let pressed = Instant::now();

    let status = loop {
        if let Some(status) = node.try_wait().expect("poll the node") {
            break status;
        }
        if pressed.elapsed() > Duration::from_secs(2) {
            let _ = node.kill();
            panic!("the node was still running 2 seconds after Ctrl+C");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(0), "it exits 0 on Ctrl+C");

    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("not running\n");
}

/// Ctrl+C in its console stops a `noos forward` that listens on a TCP address: it stops listening
/// and exits 0. Windows has no SIGTERM, so Ctrl+C is the one to test here.
#[test]
fn ctrl_c_stops_a_tcp_forward() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("exposed").assert().success();
    let this = node_id(run.config());
    // A free port below the ones Windows hands out for outgoing connections, from 49152 up, so
    // no connection takes it between here and `noos forward` listening on it.
    let port = (20_000..32_000)
        .map(|port| port + (std::process::id() % 1000) as u16)
        .find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .expect("a free port");
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    run.reset_args().args([
        "forward",
        &format!("{this}:web"),
        &format!("tcp:127.0.0.1:{port}"),
    ]);

    // Its own console, as in a person's console window, so Ctrl+C there reaches it alone. Its
    // stderr goes to a file, which shows the log of a node it failed to start.
    let stderr = StderrFile::new();
    let mut forward = run
        .std_command()
        .creation_flags(CREATE_NEW_CONSOLE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr.stdio())
        .spawn()
        .expect("start noos forward");
    drop(crate::tcp::first_connection(
        addr,
        std::net::TcpStream::connect,
    ));

    assert_eq!(run_helper("press-ctrl-c", forward.id()), 0, "press Ctrl+C");
    let pressed = Instant::now();

    let status = loop {
        if let Some(status) = forward.try_wait().expect("poll noos forward") {
            break status;
        }
        if pressed.elapsed() > Duration::from_secs(10) {
            let _ = forward.kill();
            panic!("noos forward was still running 10 seconds after Ctrl+C");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(0), "it exits 0 on Ctrl+C");
    assert!(
        std::net::TcpListener::bind(addr).is_ok(),
        "it stopped listening"
    );
}

#[test]
fn a_node_ended_with_taskkill_is_not_running_and_starts_again_as_the_same_node() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("start").assert().success();
    let id = node_id(run.config());
    let pid = node_pid(run.config());

    force_kill(pid);
    assert!(
        wait_for_exit(pid, Duration::from_secs(10)),
        "taskkill ended the node"
    );

    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("not running\n");

    run.reset_args()
        .arg("start")
        .assert()
        .success()
        .stdout("")
        .stderr("");
    assert_eq!(node_id(run.config()), id, "a restart keeps the stored key");
}

/// A Windows Firewall rule that blocks all inbound traffic for one `noos.exe`, removed when
/// dropped.
struct BlockInbound {
    name: String,
}

impl BlockInbound {
    fn program(program: &Path) -> Self {
        // The rule matches the path Windows runs the program from, so it is the full one: a
        // temp folder may be named with a short `RUNNER~1` part, which no running program has.
        let full = std::fs::canonicalize(program).expect("the program's full path");
        let full = full.display().to_string();
        let program = full.strip_prefix(r"\\?\").unwrap_or(&full);
        let name = format!("noos-test-block-{}", suffix());
        let rule = format!(
            "New-NetFirewallRule -Name '{name}' -DisplayName '{name}' -Direction Inbound \
             -Action Block -Program '{program}' -Protocol Any -Profile Any -Enabled True \
             -ErrorAction Stop | Out-Null",
        );
        run_ok(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", &rule],
        );
        Self { name }
    }
}

impl Drop for BlockInbound {
    fn drop(&mut self) {
        let _ = StdCommand::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("Remove-NetFirewallRule -Name '{}'", self.name),
            ])
            .output();
    }
}

#[test]
fn a_node_whose_inbound_traffic_is_blocked_still_joins_and_pings() {
    if !can_administer("adding a Windows Firewall rule") {
        return;
    }

    let inviter = Inviter::spawn();

    // A `noos.exe` of its own, so the rule blocks the node under test and not the inviter.
    let bin = tempfile::tempdir().expect("temp dir for a blocked noos.exe");
    let program = bin.path().join("noos.exe");
    std::fs::copy(assert_cmd::cargo::cargo_bin!("noos"), &program).expect("copy noos.exe");
    let _rule = BlockInbound::program(&program);

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.program(&program);

    run.args(["join", &inviter.invite().to_string()])
        .assert()
        .success()
        .stdout("")
        .stderr("");
    let this = node_id(run.config());

    wait_until("the blocked node to list the inviter", || {
        listed(&network(run.config())).contains(&inviter.id())
    });
    wait_until("the inviter to list the blocked node", || {
        listed(&network(inviter.config())).contains(&this)
    });

    let output = run
        .reset_args()
        .args(["ping", &inviter.id().to_string()])
        .output()
        .expect("run the blocked noos.exe");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "`noos ping` failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    let prefix = format!("{}: ", inviter.id().fmt_short());
    assert!(
        stdout.starts_with(&prefix)
            && (stdout.ends_with(" ms, direct, post-quantum\n")
                || stdout.ends_with(" ms, relayed, post-quantum\n")),
        "{stdout:?}",
    );
}

/// A standard local account, removed when dropped, logged on so a test can act as it.
struct OtherUser {
    name: String,
    logged_on: LoggedOnUser,
}

impl OtherUser {
    fn create() -> Self {
        let name = format!("noostest{}", suffix());
        let password = format!("Nx7!{}a", suffix());
        run_ok("net", &["user", &name, &password, "/add"]);

        let logged_on = LoggedOnUser::log_on(&name, &password)
            .unwrap_or_else(|err| panic!("log on as {name}: {err}"));
        Self { name, logged_on }
    }

    /// Open `path` for reading as this user.
    fn open(&self, path: &Path) -> io::Result<File> {
        self.logged_on.open(path)
    }
}

impl Drop for OtherUser {
    fn drop(&mut self) {
        let _ = StdCommand::new("net")
            .args(["user", &self.name, "/delete"])
            .output();
    }
}

#[test]
fn another_user_cannot_open_the_node_s_private_files() {
    if !can_administer("adding a local user") {
        return;
    }

    let other = OtherUser::create();
    let inviter = Inviter::spawn();

    // A folder any user can read, outside every user's profile, so only the files' own
    // permissions can keep the other user out.
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
    let shared = tempfile::Builder::new()
        .prefix("noos-shared-")
        .tempdir_in(format!("{drive}\\"))
        .expect("a folder at the root of the system drive");
    run_ok(
        "icacls",
        &[
            &shared.path().display().to_string(),
            "/grant",
            "*S-1-1-0:(OI)(CI)RX",
        ],
    );
    let readable = shared.path().join("readable.txt");
    std::fs::write(&readable, "anyone may read this").expect("write a readable file");
    other
        .open(&readable)
        .expect("the other user can read what is in the shared folder");

    // NOOS_HOME as the readable folder itself, and as a new folder inside it.
    for data_dir in [shared.path().to_owned(), shared.path().join("noos")] {
        let mut run = Noos::with_data_dir(&data_dir);
        run.args(["join", &inviter.invite().to_string()])
            .assert()
            .success();

        for name in ["secret.key", "network.json", "node.log", "node.lock"] {
            let path = data_dir.join(name);
            assert!(path.is_file(), "the node wrote {}", path.display());
            let err = other
                .open(&path)
                .expect_err(&format!("{} is private to its owner", path.display()));
            assert_eq!(
                err.kind(),
                io::ErrorKind::PermissionDenied,
                "{}: {err}",
                path.display()
            );
        }
    }
}

/// Ctrl+C in its console stops a `noos run`: the command on the member is stopped, and `noos run`
/// exits 130. Windows has no SIGTERM, so Ctrl+C is the one to test here.
#[test]
fn ctrl_c_stops_a_run_and_exits_130() {
    let mut pair = crate::run::Pair::start();
    let file = pair.there_home.path().join("pid");
    let file_arg = file.display().to_string();
    let mut command = pair
        .run_command(&["pid", &file_arg, "sleep", "60"])
        .std_command();

    // Its own console, as in a person's console window, so Ctrl+C there reaches it alone.
    let mut run = command
        .creation_flags(CREATE_NEW_CONSOLE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start noos run");
    wait_until("the command to start", || {
        std::fs::read_to_string(&file).is_ok_and(|pid| !pid.is_empty())
    });
    let pid: u32 = std::fs::read_to_string(&file)
        .expect("the pid")
        .parse()
        .expect("a process ID");

    assert_eq!(run_helper("press-ctrl-c", run.id()), 0, "press Ctrl+C");
    let pressed = Instant::now();

    let status = loop {
        if let Some(status) = run.try_wait().expect("poll noos run") {
            break status;
        }
        if pressed.elapsed() > Duration::from_secs(10) {
            let _ = run.kill();
            panic!("noos run was still running 10 seconds after Ctrl+C");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(130), "it exits 130 on Ctrl+C");
    assert!(
        wait_for_exit(pid, Duration::from_secs(10)),
        "the command on the member stopped"
    );
}

#[test]
fn another_user_cannot_open_the_runs_log() {
    use noos_node::{Client, RunEvent};

    if !can_administer("adding a local user") {
        return;
    }

    let other = OtherUser::create();
    let inviter = Inviter::spawn();

    // A folder any user can read, as in `another_user_cannot_open_the_node_s_private_files`.
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
    let shared = tempfile::Builder::new()
        .prefix("noos-shared-")
        .tempdir_in(format!("{drive}\\"))
        .expect("a folder at the root of the system drive");
    run_ok(
        "icacls",
        &[
            &shared.path().display().to_string(),
            "/grant",
            "*S-1-1-0:(OI)(CI)RX",
        ],
    );

    // A member that keeps its state there, and lets the inviter run a command on it.
    let mut member = Noos::with_data_dir(shared.path());
    member
        .args(["join", &inviter.invite().to_string()])
        .assert()
        .success();
    member
        .reset_args()
        .args(["accept-runs", "add", &inviter.id().to_string()])
        .assert()
        .success();
    let member_id = node_id(member.config());

    let program = crate::common::test_run_program();
    let command = vec![
        program.display().to_string().into_bytes(),
        b"exit".to_vec(),
        b"0".to_vec(),
    ];
    let config = inviter.config().clone();
    inviter.node().block_on(async {
        let client = Client::connect(&config).await.expect("connect");
        let (_input, mut output) = client.run(member_id, command).await.expect("run");
        loop {
            match output.next().await.expect("the run's events") {
                RunEvent::Exited(code) => break assert_eq!(code, 0),
                RunEvent::Lost => panic!("the connection was lost"),
                _ => (),
            }
        }
    });

    let log = member.config().runs_log_path();
    assert!(log.is_file(), "the member wrote {}", log.display());
    let err = other
        .open(&log)
        .expect_err("runs.log is private to its owner");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
}

/// The token a client attaches to the tree on a TCP address with, `9p-token`, is private to the
/// user the node runs as, even in a data folder other users can read.
#[test]
fn another_user_cannot_open_the_9p_token() {
    if !can_administer("adding a local user") {
        return;
    }

    let other = OtherUser::create();

    // A folder any user can read, as in `another_user_cannot_open_the_node_s_private_files`.
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
    let shared = tempfile::Builder::new()
        .prefix("noos-shared-")
        .tempdir_in(format!("{drive}\\"))
        .expect("a folder at the root of the system drive");
    run_ok(
        "icacls",
        &[
            &shared.path().display().to_string(),
            "/grant",
            "*S-1-1-0:(OI)(CI)RX",
        ],
    );

    let mut node = Noos::with_data_dir(shared.path());
    node.env(
        noos_node::ENV_9P_ADDRESS,
        format!("127.0.0.1:{}", crate::tcp::free_port()),
    );
    node.arg("start").assert().success();

    let token = node.config().tree_token_path();
    assert!(token.is_file(), "the node wrote {}", token.display());
    let err = other
        .open(&token)
        .expect_err("9p-token is private to its owner");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
}

/// The copy `noos run --here` runs a command in is private to the user the member's node runs as,
/// even in a data folder other users can read.
#[test]
fn another_user_cannot_open_a_runs_copy_of_a_folder() {
    if !can_administer("adding a local user") {
        return;
    }

    let other = OtherUser::create();

    // A folder any user can read, as in `another_user_cannot_open_the_node_s_private_files`.
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
    let shared = tempfile::Builder::new()
        .prefix("noos-shared-")
        .tempdir_in(format!("{drive}\\"))
        .expect("a folder at the root of the system drive");
    run_ok(
        "icacls",
        &[
            &shared.path().display().to_string(),
            "/grant",
            "*S-1-1-0:(OI)(CI)RX",
        ],
    );

    // A member that keeps its state there, and lets the other node run commands on it.
    let mut member = Noos::with_data_dir(shared.path());
    let invite = member.arg("invite").output().expect("run noos invite");
    assert!(invite.status.success(), "`noos invite` failed");
    let invite = String::from_utf8_lossy(&invite.stdout)
        .trim_end()
        .to_owned();
    let mut here = noos();
    here.args(["join", &invite]).assert().success();
    let here_id = node_id(here.config());
    let member_id = node_id(member.config());
    member
        .reset_args()
        .args(["accept-runs", "add", &here_id.to_string()])
        .assert()
        .success();

    let dir = tempfile::tempdir().expect("a folder to run in");
    std::fs::write(dir.path().join("a.txt"), "private").expect("a file");
    let signals = tempfile::tempdir().expect("a folder for the go signal");
    let go = signals.path().join("go");
    let mut running = here
        .current_dir(dir.path())
        .reset_args()
        .args(["run", &member_id.to_string(), "--here", "--"])
        .arg(crate::common::test_run_program())
        .args(["cwd", "out", "ready", "wait"])
        .arg(&go)
        .spawn();
    let copy = std::path::PathBuf::from(running.stdout_line());
    assert_eq!(running.stdout_line(), "ready");

    let err = other
        .open(&copy.join("a.txt"))
        .expect_err("the copy is private to its owner");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");

    std::fs::write(&go, "").expect("let the command end");
    assert_eq!(running.wait().code(), Some(0));
}

/// Start `run`'s foreground node in a console of its own, as in a person's console window, so a
/// console event there reaches it alone, and wait until it has written its `started` line. Its
/// output is dropped: a foreground node prints nothing, which `log_lifecycle` checks.
fn foreground_in_own_console(run: &mut Noos) -> Child {
    run.args(["start", "--foreground"]);
    let node = run
        .std_command()
        .creation_flags(CREATE_NEW_CONSOLE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start a foreground node");
    wait_for_client(run.config());
    crate::log_lifecycle::wait_for_lines(run.config(), 1);
    node
}

/// Wait up to 10 seconds for `node` to exit, and check it exited 0.
fn exits_0(node: &mut Child) {
    assert!(
        wait_for_exit(node.id(), Duration::from_secs(10)),
        "the node exited",
    );
    let status = node.wait().expect("wait for the node");
    assert_eq!(status.code(), Some(0), "it exits 0");
}

/// Ctrl+C in its console stops a foreground node, which logs it as `Ctrl+C`.
#[test]
fn ctrl_c_is_logged_for_a_foreground_node() {
    use crate::log_lifecycle::{assert_started, assert_stopped, lines, log, now};

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let from = now();
    let mut node = foreground_in_own_console(&mut run);

    let stopping = now();
    assert_eq!(run_helper("press-ctrl-c", node.id()), 0, "press Ctrl+C");
    exits_0(&mut node);
    let to = now();

    let text = log(run.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "Ctrl+C", stopping, to);
}

/// A foreground node running in a pseudoconsole, the kind of console Windows Terminal gives each
/// of its tabs, with this test as its terminal: what the test types reaches the console as a
/// person's keys would, and dropping `console` closes it as closing the tab does.
struct PseudoconsoleNode {
    console: portable_pty::PtyPair,
    node: Box<dyn portable_pty::Child + Send + Sync>,
    /// The console's input, shared with the thread that answers what it asks the terminal.
    input: std::sync::Arc<std::sync::Mutex<Box<dyn io::Write + Send>>>,
}

impl PseudoconsoleNode {
    /// Start `run`'s foreground node in a pseudoconsole of its own, and wait until it has written
    /// its `started` line.
    fn start(run: &mut Noos) -> PseudoconsoleNode {
        use std::{
            io::Read,
            sync::{Arc, Mutex},
        };

        use portable_pty::{CommandBuilder, PtySize, native_pty_system};

        run.args(["start", "--foreground"]);
        let noos = run.std_command();
        let mut command = CommandBuilder::new(noos.get_program());
        command.args(noos.get_args());
        for (key, value) in noos.get_envs() {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            }
        }

        let console = native_pty_system()
            .openpty(PtySize::default())
            .expect("open a pseudoconsole");
        let node = console
            .slave
            .spawn_command(command)
            .expect("start a foreground node in it");

        // A thread is the terminal's screen: the console asks it where its cursor is, and waits
        // for the answer, and it can't close until what it wrote has been read.
        let mut output = console.master.try_clone_reader().expect("read the console");
        let input = Arc::new(Mutex::new(
            console.master.take_writer().expect("write to the console"),
        ));
        let answers = Arc::clone(&input);
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(read) = Read::read(&mut output, &mut buf) {
                if read == 0 {
                    break;
                }
                if buf[..read].windows(4).any(|bytes| bytes == b"\x1b[6n") {
                    let mut input = answers.lock().unwrap_or_else(|err| err.into_inner());
                    let _ = io::Write::write_all(&mut *input, b"\x1b[1;1R");
                    let _ = io::Write::flush(&mut *input);
                }
            }
        });

        wait_for_client(run.config());
        crate::log_lifecycle::wait_for_lines(run.config(), 1);
        PseudoconsoleNode {
            console,
            node,
            input,
        }
    }

    /// Type `keys` into the console.
    fn type_keys(&self, keys: &[u8]) {
        let mut input = self.input.lock().unwrap_or_else(|err| err.into_inner());
        io::Write::write_all(&mut *input, keys).expect("type into the console");
        io::Write::flush(&mut *input).expect("type into the console");
    }

    /// Close the console, on a thread the test doesn't wait for, since closing a pseudoconsole
    /// may wait for its processes to exit, and return the node's process, which the test ends.
    fn close(self) -> Box<dyn portable_pty::Child + Send + Sync> {
        let console = self.console;
        std::thread::spawn(move || drop(console));
        self.node
    }

    /// End the node's process, if it is still there, and close the console.
    fn end(mut self) {
        let _ = portable_pty::ChildKiller::kill(&mut *self.node);
        drop(self.close());
    }
}

/// Wait up to 10 seconds for `config`'s log to have its `stopped` line, and return the log. When
/// it doesn't come, fail saying what `node` was doing instead: whether its process ended, and
/// with what, and whether it still answered on its pipe, which it stops doing as it shuts down.
fn wait_for_stopped_line(
    config: &Config,
    node: &mut (dyn portable_pty::Child + Send + Sync),
) -> String {
    use crate::log_lifecycle::log;

    let written = |text: &str| text.ends_with('\n') && text.lines().count() >= 2;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut exited = None;
    while !written(&log(config)) && Instant::now() < deadline {
        if exited.is_none() {
            exited = portable_pty::Child::try_wait(&mut *node).expect("poll the node");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let text = log(config);
    if !written(&text) {
        let answering = node_running(config);
        let exited = exited.or_else(|| portable_pty::Child::try_wait(&mut *node).ok().flatten());
        let _ = portable_pty::ChildKiller::kill(&mut *node);
        let process = match exited {
            Some(status) => format!("exited with {:#x}", status.exit_code()),
            None => "was still running".to_owned(),
        };
        let pipe = if answering {
            "still answered"
        } else {
            "no longer answered"
        };
        panic!(
            "no stopped line within 10 seconds: the node {process}, and it {pipe} on its pipe. \
             node.log: {text:?}"
        );
    }
    text
}

/// Ctrl+Break in its console stops a foreground node, which logs it as `Ctrl+Break`.
///
/// The test types it as Windows Terminal does, as a win32-input-mode key: Ctrl held with
/// `VK_CANCEL`, the key Ctrl+Break makes, down and then up. That is a key the console reads, as
/// it reads a person's, so it raises the Ctrl+Break event itself.
#[test]
fn ctrl_break_is_logged_for_a_foreground_node() {
    use crate::log_lifecycle::{assert_started, assert_stopped, lines, now};

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let from = now();
    let mut node = PseudoconsoleNode::start(&mut run);

    // `ESC [ Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`: VK_CANCEL (3), the scan code of Break (70), no
    // character, key down then up, LEFT_CTRL_PRESSED (8), once.
    let stopping = now();
    node.type_keys(b"\x1b[3;70;0;1;8;1_\x1b[3;70;0;0;8;1_");
    let text = wait_for_stopped_line(run.config(), &mut *node.node);
    let to = now();

    let deadline = Instant::now() + Duration::from_secs(10);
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
    let status = status.expect("the node exits within 10 seconds of Ctrl+Break");
    assert_eq!(status.exit_code(), 0, "it exits 0");
}

/// Closing its console stops a foreground node, which logs it as `the console closing` once it
/// has shut down.
///
/// The test closes a pseudoconsole as closing a Windows Terminal tab does, which sends the node
/// the same event as a console window's close button. That button can't be pressed on the Gate
/// workflow's Windows runner: the message that presses it there reached no node, which went on
/// answering on its pipe.
///
/// The test waits for the line, not for the process to exit: once a console has closed, Windows
/// ends what is left of its processes on a timeout of its own, so the test ends it itself.
#[test]
fn a_console_closing_is_logged_for_a_foreground_node() {
    use crate::log_lifecycle::{assert_started, assert_stopped, lines, now};

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let from = now();
    let node = PseudoconsoleNode::start(&mut run);

    let stopping = now();
    let mut node = node.close();
    let text = wait_for_stopped_line(run.config(), &mut *node);
    let to = now();
    assert!(
        !node_running(run.config()),
        "the node has shut down: nothing answers on its pipe",
    );
    let _ = portable_pty::ChildKiller::kill(&mut *node);

    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "the console closing", stopping, to);
}

/// The log a foreground node creates in a folder other users can read keeps the access list a
/// background node's gets: no other user can open it.
#[test]
fn another_user_cannot_open_a_foreground_node_s_log() {
    if !can_administer("adding a local user") {
        return;
    }

    let other = OtherUser::create();

    // A folder any user can read, as in `another_user_cannot_open_the_node_s_private_files`.
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
    let shared = tempfile::Builder::new()
        .prefix("noos-shared-")
        .tempdir_in(format!("{drive}\\"))
        .expect("a folder at the root of the system drive");
    run_ok(
        "icacls",
        &[
            &shared.path().display().to_string(),
            "/grant",
            "*S-1-1-0:(OI)(CI)RX",
        ],
    );

    let mut run = Noos::with_data_dir(shared.path());
    let mut running = run.args(["start", "--foreground"]).spawn();
    wait_for_client(run.config());
    crate::log_lifecycle::wait_for_lines(run.config(), 1);

    let log = run.config().log_path();
    let err = other
        .open(&log)
        .expect_err("node.log is private to its owner");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");

    run.stop_node();
    assert!(running.wait().success(), "the node exits 0");
}

/// `noos --start-as-user <FILE>`, the hidden form a command run from an elevated shell starts,
/// through `runas`, to start the node as the user: it starts the node with the environment in
/// `FILE`, NUL-separated names and values, and none of its own, and deletes the file. Its
/// `NOOS_HOME` is the file's, so the node runs there and not where the command's own points.
#[test]
fn start_as_user_starts_the_node_with_the_environment_of_its_file() {
    let run = noos();
    let mut other = noos();
    let dir = tempfile::tempdir().expect("a temp dir for the file");
    let file = dir.path().join("vars.env");
    let mut text = String::new();
    for (key, value) in std::env::vars() {
        if key.starts_with("NOOS_") || key.contains('=') {
            continue;
        }
        text.push_str(&format!("{key}\0{value}\0"));
    }
    text.push_str(&format!(
        "{ENV_HOME}\0{}\0NOOS_NETWORK\0local\0",
        run.config().data_dir.display()
    ));
    std::fs::write(&file, text).expect("write the file");

    other
        .arg("--start-as-user")
        .arg(&file)
        .assert()
        .success()
        .stdout("")
        .stderr("");

    assert!(
        node_running(run.config()),
        "the node runs in the file's NOOS_HOME"
    );
    assert!(
        !node_running(other.config()),
        "and not in the command's own"
    );
    assert!(!file.exists(), "the file is deleted");
}

/// A pipe as an elevated `noos start --foreground` serves it to the node it runs as the user, on
/// a runtime of its own, which it is to be used on, and that node, `noos --foreground-for
/// <PIPE>`, started with `run`'s environment and connected.
fn foreground_for(
    run: &mut Noos,
) -> (
    tokio::runtime::Runtime,
    tokio::net::windows::named_pipe::NamedPipeServer,
    std::process::Child,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime for the pipe");
    let name = format!(r"\\.\pipe\noos-test-foreground-{}", suffix());
    let server = runtime
        .block_on(async {
            tokio::net::windows::named_pipe::ServerOptions::new()
                .first_pipe_instance(true)
                .create(&name)
        })
        .expect("create the pipe");
    run.args(["--foreground-for", &name]);
    let node = run
        .std_command()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start noos --foreground-for");
    runtime
        .block_on(server.connect())
        .expect("the node connects");
    wait_for_client(run.config());
    crate::log_lifecycle::wait_for_lines(run.config(), 1);
    (runtime, server, node)
}

/// The node an elevated `noos start --foreground` runs as the user stops for the console events
/// that command passes on through their pipe, as for its own, and logs them so: here Ctrl+C. It
/// then says `ok` through the pipe, for that command to exit 0 with, and exits 0 itself.
#[test]
fn a_foreground_node_for_another_command_stops_for_its_ctrl_c() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::log_lifecycle::{assert_started, assert_stopped, lines, log, now};

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let from = now();
    let (runtime, mut server, mut node) = foreground_for(&mut run);

    let stopping = now();
    let answer = runtime
        .block_on(async {
            server.write_all(b"c").await?;
            let mut answer = String::new();
            server.read_to_string(&mut answer).await?;
            Ok::<_, io::Error>(answer)
        })
        .expect("talk to the node");
    exits_0(&mut node);
    let to = now();

    assert_eq!(answer, "ok\n");
    let text = log(run.config());
    let lines = lines(&text);
    assert_eq!(lines.len(), 2, "two lines: {text:?}");
    assert_started(lines[0], from, stopping);
    assert_stopped(lines[1], "Ctrl+C", stopping, to);
}

/// When the command it runs for ends, as if killed, so does that node: at once, exit code 1,
/// with no `stopped` line, as a foreground node killed with no chance to shut down.
#[test]
fn a_foreground_node_for_another_command_ends_with_it() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let (runtime, server, mut node) = foreground_for(&mut run);

    drop(server);
    drop(runtime);

    assert!(
        wait_for_exit(node.id(), Duration::from_secs(10)),
        "the node exited",
    );
    assert_eq!(node.wait().expect("wait for it").code(), Some(1));
    let text = crate::log_lifecycle::log(run.config());
    assert_eq!(
        crate::log_lifecycle::lines(&text).len(),
        1,
        "only its started line: {text:?}"
    );
    assert!(!node_running(run.config()), "the node is gone");
}
