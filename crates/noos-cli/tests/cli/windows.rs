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

const HELPER_JOB: &str = "NOOS_CLI_TEST_CONSOLE_HELPER";

const NO_CONSOLE: i32 = 11;

const HAS_CONSOLE: i32 = 10;

const NO_DATA_DIR: &str = "noos: no data directory: set NOOS_HOME, or LOCALAPPDATA for a default\n";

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
            Err(err) if err.raw_os_error() == Some(ERROR_INVALID_HANDLE.cast_signed()) => {
                std::process::exit(NO_CONSOLE);
            }
            Err(err) => panic!("could not attach to {pid}'s console: {err}"),
        },
        "press-ctrl-c" => {
            let console = console.unwrap_or_else(|err| panic!("attach to {pid}'s console: {err}"));
            let pressed = console.press_ctrl_c();
            drop(console);
            pressed.unwrap_or_else(|err| panic!("press Ctrl+C: {err}"));
            std::process::exit(0);
        }
        "close-console" => {
            let console = console.unwrap_or_else(|err| panic!("attach to {pid}'s console: {err}"));
            let closed = console.close_window();
            drop(console);
            closed.unwrap_or_else(|err| panic!("close {pid}'s console: {err}"));
            std::process::exit(0);
        }
        other => panic!("no such job {other:?}"),
    }
}

pub(crate) fn run_helper(action: &str, pid: u32) -> i32 {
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

pub(crate) fn node_pid(config: &Config) -> u32 {
    wait_for_client(config);

    let deadline = Instant::now() + Duration::from_secs(10);
    let pipe = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&config.socket_path)
        {
            Ok(pipe) => break pipe,
            Err(err) if Instant::now() < deadline => {
                let _ = err;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => panic!("open {}: {err}", config.socket_path.display()),
        }
    };

    pipe_server_pid(&pipe).unwrap_or_else(|err| panic!("ask the pipe for its server: {err}"))
}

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

fn suffix() -> String {
    use std::fmt::Write as _;
    let dir = tempfile::tempdir().expect("a temp dir to name things after");
    let name = dir.path().file_name().expect("a temp dir has a name");
    let mut hex = String::new();
    for byte in name.as_encoded_bytes() {
        let _ = write!(hex, "{byte:02x}");
    }
    hex.chars().rev().take(8).collect()
}

pub(crate) fn can_administer(what: &str) -> bool {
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

#[test]
fn ctrl_c_stops_a_tcp_forward() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    run.arg("exposed").assert().success();
    let this = node_id(run.config());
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

struct BlockInbound {
    name: String,
}

impl BlockInbound {
    fn program(program: &Path) -> Self {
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

#[test]
fn ctrl_c_stops_a_run_and_exits_130() {
    let mut pair = crate::run::Pair::start();
    let file = pair.there_home.path().join("pid");
    let file_arg = file.display().to_string();
    let mut command = pair
        .run_command(&["pid", &file_arg, "sleep", "60"])
        .std_command();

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

#[test]
fn another_user_cannot_open_the_9p_token() {
    if !can_administer("adding a local user") {
        return;
    }

    let other = OtherUser::create();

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

#[test]
fn another_user_cannot_open_a_runs_copy_of_a_folder() {
    if !can_administer("adding a local user") {
        return;
    }

    let other = OtherUser::create();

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

pub(crate) fn foreground_in_own_console(run: &mut Noos) -> Child {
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

pub(crate) fn exits_0(node: &mut Child) {
    assert!(
        wait_for_exit(node.id(), Duration::from_secs(10)),
        "the node exited",
    );
    let status = node.wait().expect("wait for the node");
    assert_eq!(status.code(), Some(0), "it exits 0");
}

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

pub(crate) struct PseudoconsoleNode {
    console: portable_pty::PtyPair,
    pub(crate) node: Box<dyn portable_pty::Child + Send + Sync>,
    input: std::sync::Arc<std::sync::Mutex<Box<dyn io::Write + Send>>>,
}

impl PseudoconsoleNode {
    pub(crate) fn start(run: &mut Noos) -> PseudoconsoleNode {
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
                    let mut input = answers
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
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

    pub(crate) fn type_keys(&self, keys: &[u8]) {
        let mut input = self
            .input
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        io::Write::write_all(&mut *input, keys).expect("type into the console");
        io::Write::flush(&mut *input).expect("type into the console");
    }

    pub(crate) fn close(self) -> Box<dyn portable_pty::Child + Send + Sync> {
        let console = self.console;
        std::thread::spawn(move || drop(console));
        self.node
    }

    pub(crate) fn end(mut self) {
        let _ = portable_pty::ChildKiller::kill(&mut *self.node);
        drop(self.close());
    }
}

pub(crate) fn wait_for_stopped_line(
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

#[test]
fn ctrl_break_is_logged_for_a_foreground_node() {
    use crate::log_lifecycle::{assert_started, assert_stopped, lines, now};

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    let from = now();
    let mut node = PseudoconsoleNode::start(&mut run);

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

#[test]
fn another_user_cannot_open_a_foreground_node_s_log() {
    if !can_administer("adding a local user") {
        return;
    }

    let other = OtherUser::create();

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

#[test]
fn start_as_user_starts_the_node_with_the_environment_of_its_file() {
    use std::fmt::Write as _;
    let run = noos();
    let mut other = noos();
    let dir = tempfile::tempdir().expect("a temp dir for the file");
    let file = dir.path().join("vars.env");
    let mut text = String::new();
    for (key, value) in std::env::vars() {
        if key.starts_with("NOOS_") || key.contains('=') {
            continue;
        }
        let _ = write!(text, "{key}\0{value}\0");
    }
    let _ = write!(
        text,
        "{ENV_HOME}\0{}\0NOOS_NETWORK\0local\0",
        run.config().data_dir.display()
    );
    std::fs::write(&file, text).expect("write the file");

    if elevated() {
        let exe = other.std_command().get_program().to_owned();
        run_ok(
            r"C:\Windows\System32\runas.exe",
            &[
                "/trustlevel:0x20000",
                &format!(
                    "\"{}\" --start-as-user \"{}\"",
                    Path::new(&exe).display(),
                    file.display()
                ),
            ],
        );
        wait_for_client(run.config());
    } else {
        other
            .arg("--start-as-user")
            .arg(&file)
            .assert()
            .success()
            .stdout("")
            .stderr("");
    }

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
