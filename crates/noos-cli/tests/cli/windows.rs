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
    ffi::OsStr,
    fs::File,
    io,
    os::windows::{ffi::OsStrExt, io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Command as StdCommand, Stdio},
    time::{Duration, Instant},
};

use noos_node::{Config, ENV_HOME};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_INVALID_HANDLE, GetLastError, HANDLE, HWND, LPARAM, WAIT_OBJECT_0,
    },
    Security::{
        GetTokenInformation, ImpersonateLoggedOnUser, LOGON32_LOGON_INTERACTIVE,
        LOGON32_LOGON_NETWORK, LOGON32_PROVIDER_DEFAULT, LogonUserW, RevertToSelf, TOKEN_ELEVATION,
        TOKEN_QUERY, TokenElevation,
    },
    System::{
        Console::{
            AttachConsole, CTRL_C_EVENT, FreeConsole, GenerateConsoleCtrlEvent, GetConsoleWindow,
            SetConsoleCtrlHandler,
        },
        Pipes::GetNamedPipeServerProcessId,
        Threading::{
            CREATE_NEW_CONSOLE, DETACHED_PROCESS, GetCurrentProcess, OpenProcess, OpenProcessToken,
            PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
        },
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    },
};

use crate::common::{
    Inviter, Noos, SAMPLE_INVITE, STRANGER_HEX, listed, network, node_id, node_running, noos,
    wait_for_client, wait_until,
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

    // SAFETY: plain Win32 calls on a process ID and on this process's own console state.
    unsafe {
        let attached = AttachConsole(pid) != 0;
        let error = GetLastError();
        match action {
            "has-console" => {
                if attached {
                    FreeConsole();
                    std::process::exit(HAS_CONSOLE);
                }
                if error == ERROR_INVALID_HANDLE {
                    std::process::exit(NO_CONSOLE);
                }
                panic!("could not attach to {pid}'s console: error {error}");
            }
            "press-ctrl-c" => {
                assert!(attached, "attach to {pid}'s console: error {error}");
                // Ctrl+C reaches every process on a console, this one included, which ignores it.
                SetConsoleCtrlHandler(None, 1);
                let pressed = GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) != 0;
                let error = GetLastError();
                FreeConsole();
                assert!(pressed, "press Ctrl+C: error {error}");
                std::process::exit(0);
            }
            "close-console" => {
                assert!(attached, "attach to {pid}'s console: error {error}");
                let window = GetConsoleWindow();
                assert!(!window.is_null(), "{pid}'s console has a window");
                // What clicking the window's close button sends it.
                let posted = PostMessageW(window, WM_CLOSE, 0, 0) != 0;
                FreeConsole();
                assert!(posted, "close {pid}'s console");
                std::process::exit(0);
            }
            other => panic!("no such job {other:?}"),
        }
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

    let mut pid = 0;
    // SAFETY: `pipe` is an open pipe handle for the length of the call.
    let found = unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle() as HANDLE, &mut pid) };
    assert!(
        found != 0,
        "ask the pipe for its server: {}",
        io::Error::last_os_error()
    );
    pid
}

/// Wait up to `limit` for process `pid` to end. A process that is already gone has ended.
fn wait_for_exit(pid: u32, limit: Duration) -> bool {
    // SAFETY: a handle opened here and closed here, waited on in between.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return true;
        }
        let waited = WaitForSingleObject(process, limit.as_millis() as u32);
        CloseHandle(process);
        waited == WAIT_OBJECT_0
    }
}

/// The visible top-level windows process `pid` owns.
fn visible_windows(pid: u32) -> usize {
    struct Search {
        pid: u32,
        found: usize,
    }

    unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> i32 {
        // SAFETY: `search` is the `Search` `visible_windows` passed, alive for the whole call.
        unsafe {
            let search = &mut *(search as *mut Search);
            let mut owner = 0;
            GetWindowThreadProcessId(window, &mut owner);
            if owner == search.pid && IsWindowVisible(window) != 0 {
                search.found += 1;
            }
        }
        1
    }

    let mut search = Search { pid, found: 0 };
    // SAFETY: `visit` only touches `search`, which outlives the call.
    unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    search.found
}

/// A Windows string, for the Win32 calls that take one.
fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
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

/// Whether this test runs as an administrator, which adding a firewall rule or a user takes.
fn elevated() -> bool {
    // SAFETY: a token handle opened here and closed here, and a fixed-size struct it fills.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut length = 0;
        let read = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        );
        CloseHandle(token);
        read != 0 && elevation.TokenIsElevated != 0
    }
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
    // SAFETY: a handle opened here and closed here, used once in between.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, pid);
        assert!(
            !process.is_null(),
            "open {pid}: {}",
            io::Error::last_os_error()
        );
        let ended = TerminateProcess(process, 1) != 0;
        let error = io::Error::last_os_error();
        CloseHandle(process);
        assert!(ended, "end {pid}: {error}");
    }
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

#[test]
fn a_node_outlives_the_console_that_started_it() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let run = Noos::in_dir(&dir);

    // A console of its own, as a person's console window is, running `noos start` at its
    // prompt and staying open after it.
    let noos = run.std_command();
    let mut shell = StdCommand::new("cmd.exe");
    for (key, value) in noos.get_envs() {
        match value {
            Some(value) => shell.env(key, value),
            None => shell.env_remove(key),
        };
    }
    let program = Path::new(noos.get_program()).display().to_string();
    let mut console = shell
        .raw_arg(format!("/k \"\"{program}\" start\""))
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .expect("open a console running `noos start`");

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

    // Its own console, as in a person's console window, so Ctrl+C there reaches it alone.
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

    // Its own console, as in a person's console window, so Ctrl+C there reaches it alone.
    let mut forward = run
        .std_command()
        .creation_flags(CREATE_NEW_CONSOLE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start noos forward");
    wait_until("`noos forward` to listen", || {
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
    });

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
    token: HANDLE,
}

impl OtherUser {
    fn create() -> Self {
        let name = format!("noostest{}", suffix());
        let password = format!("Nx7!{}a", suffix());
        run_ok("net", &["user", &name, &password, "/add"]);

        let mut token: HANDLE = std::ptr::null_mut();
        let (user, domain, secret) = (wide(&name), wide("."), wide(&password));
        let logged_on = [LOGON32_LOGON_NETWORK, LOGON32_LOGON_INTERACTIVE]
            .into_iter()
            .any(|kind| {
                // SAFETY: NUL-terminated strings, and a handle out-parameter.
                unsafe {
                    LogonUserW(
                        user.as_ptr(),
                        domain.as_ptr(),
                        secret.as_ptr(),
                        kind,
                        LOGON32_PROVIDER_DEFAULT,
                        &mut token,
                    ) != 0
                }
            });
        let user = Self { name, token };
        assert!(
            logged_on,
            "log on as {}: {}",
            user.name,
            io::Error::last_os_error()
        );
        user
    }

    /// Open `path` for reading as this user.
    fn open(&self, path: &Path) -> io::Result<File> {
        // SAFETY: impersonation of this thread only, undone before returning.
        unsafe {
            assert!(
                ImpersonateLoggedOnUser(self.token) != 0,
                "act as {}: {}",
                self.name,
                io::Error::last_os_error(),
            );
            let opened = File::open(path);
            assert!(RevertToSelf() != 0, "stop acting as {}", self.name);
            opened
        }
    }
}

impl Drop for OtherUser {
    fn drop(&mut self) {
        // SAFETY: the token LogonUserW returned, closed once.
        unsafe {
            if !self.token.is_null() {
                CloseHandle(self.token);
            }
        }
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
