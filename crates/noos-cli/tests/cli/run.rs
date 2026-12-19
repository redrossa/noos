//! `noos run`: a command run on a member, its input and output carried both ways, its exit code
//! passed on, and `noos run`'s own failures told apart from it.
//!
//! The member is a `noos` node of its own, started by the commands a person would run, in an
//! environment the test chooses: its own home directory and a variable only it has. The command it
//! runs is `noos-test-run` (see `tests/stub/run.rs`), so every platform runs the same program.

use std::{
    io::Write,
    path::Path,
    process::{Output, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use noos_node::{Invite, NetworkId, NodeId};
use tempfile::TempDir;

use crate::common::{
    Inviter, LocalNode, Noos, Running, STRANGER_HEX, listed, network, node_id, seed_network_in,
    test_run_program, wait_until,
};

/// What `noos run`'s own failures exit with.
pub(crate) const RUN_FAILURE: i32 = 255;

/// The variable only the member's node has, which a command run there sees.
pub(crate) const MEMBER_VAR: &str = "NOOS_TEST_RUN_MEMBER";

/// Its value.
pub(crate) const MEMBER_VALUE: &str = "set on the member's node";

/// Two `noos` nodes in one network: `here`, where `noos run` runs, and `there`, the member it runs
/// commands on, whose node has a home directory of its own and [`MEMBER_VAR`] set.
///
/// Its fields go in the order they stop: both nodes before their folders.
pub(crate) struct Pair {
    pub(crate) here: Noos,
    pub(crate) there: Noos,
    _here_dir: TempDir,
    _there_dir: TempDir,
    /// The home directory of the user `there`'s node runs as.
    pub(crate) there_home: TempDir,
    pub(crate) here_id: NodeId,
    pub(crate) there_id: NodeId,
}

impl Pair {
    /// Two nodes in one network, where `there` lets `here` run commands on it.
    pub(crate) fn start() -> Self {
        let mut pair = Self::joined();
        pair.allow();
        pair
    }

    /// Two nodes in one network, where `there` lets nobody run commands on it.
    pub(crate) fn joined() -> Self {
        Self::joined_with(|_| {})
    }

    /// [`Pair::joined`], with `change` made to `here` before its node starts: a variable it, and
    /// its node, have, say.
    pub(crate) fn joined_with(change: impl FnOnce(&mut Noos)) -> Self {
        let here_dir = tempfile::tempdir().expect("here's NOOS_HOME");
        let there_dir = tempfile::tempdir().expect("there's NOOS_HOME");
        let there_home = tempfile::tempdir().expect("the home of there's user");

        let mut there = Noos::in_dir(&there_dir);
        there
            .env("HOME", there_home.path())
            .env("USERPROFILE", there_home.path())
            .env(MEMBER_VAR, MEMBER_VALUE);
        let output = there.arg("invite").output().expect("run noos invite");
        assert!(output.status.success(), "`noos invite` failed");
        let code: Invite = String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .parse()
            .expect("`noos invite` prints a code");

        let mut here = Noos::in_dir(&here_dir);
        change(&mut here);
        here.args(["join", &code.to_string()]).assert().success();

        let here_id = node_id(here.config());
        let there_id = node_id(there.config());
        wait_until("there to list here", || {
            listed(&network(there.config())).contains(&here_id)
        });

        Self {
            here,
            there,
            _here_dir: here_dir,
            _there_dir: there_dir,
            there_home,
            here_id,
            there_id,
        }
    }

    /// `there` lets `here` run commands on it.
    pub(crate) fn allow(&mut self) {
        self.there
            .reset_args()
            .args(["accept-runs", "add", &self.here_id.to_string()])
            .assert()
            .success()
            .stdout("")
            .stderr("");
    }

    /// `noos run <there> -- noos-test-run <steps>` on `here`, ready to run.
    pub(crate) fn run_command(&mut self, steps: &[&str]) -> &mut Noos {
        let there = self.there_id.to_string();
        self.here
            .reset_args()
            .args(["run", &there, "--"])
            .arg(test_run_program())
            .args(steps)
    }

    /// Run `noos-test-run <steps>` on `there` from `here`, and wait for it.
    pub(crate) fn run(&mut self, steps: &[&str]) -> Output {
        self.run_command(steps).output().expect("run noos run")
    }

    /// The lines of `there`'s `runs.log`, none when it isn't there.
    pub(crate) fn there_log(&self) -> Vec<String> {
        log_lines(self.there.config())
    }
}

/// The lines of the `runs.log` of the node in `config`, none when it isn't there.
pub(crate) fn log_lines(config: &noos_node::Config) -> Vec<String> {
    match std::fs::read_to_string(config.runs_log_path()) {
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(_) => Vec::new(),
    }
}

/// Expect `output` to be one of `noos run`'s own failures: exit 255, nothing on stdout, and exactly
/// `error` on stderr.
pub(crate) fn assert_run_failure(output: &Output, error: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(RUN_FAILURE), "{stderr}");
    assert_eq!(stderr, format!("noos: {error}\n"));
    assert!(output.stdout.is_empty(), "printed nothing");
}

/// Expect `output` to be a command's success: exit 0, nothing said on stderr.
fn assert_ran(output: &Output) {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty(), "said nothing");
}

/// The hex of `bytes`, as `noos-test-run args` prints an argument.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, b| {
        let _ = write!(text, "{b:02x}");
        text
    })
}

/// The command is started with exactly the arguments it was given: nothing a shell would read,
/// such as spaces, quotes, globs and variables, is read, and empty arguments and flags are kept.
#[test]
fn the_command_gets_exactly_its_arguments() {
    use std::fmt::Write as _;
    let mut pair = Pair::start();
    let given = [
        "two words",
        "",
        "'single'",
        "\"double\"",
        "*",
        "$HOME",
        "%USERPROFILE%",
        "a;b|c&d",
        "--help",
        "-",
        "--",
        "nöde ünïcödé",
        "back\\slash\\",
    ];
    let mut steps = vec!["args"];
    steps.extend(given);

    let output = pair.run(&steps);

    assert_ran(&output);
    let expected: String = given.iter().fold(String::new(), |mut text, arg| {
        let _ = writeln!(text, "{}", hex(arg.as_bytes()));
        text
    });
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
}

/// An argument that isn't UTF-8 reaches a command on Linux or macOS byte for byte.
#[cfg(unix)]
#[test]
fn an_argument_that_is_not_utf8_reaches_the_command_unchanged() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let mut pair = Pair::start();
    let odd = OsString::from_vec(vec![b'f', 0xff, b'o', 0x80]);

    let output = pair
        .run_command(&["args"])
        .arg(&odd)
        .output()
        .expect("run noos run");

    assert_ran(&output);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "66ff6f80\n");
}

/// Both paths as the system has them, so a link in a temp folder, such as macOS's `/var`, doesn't
/// make the same folder look like two.
fn same_dir(a: &Path, b: &Path) -> bool {
    a.canonicalize().expect("a folder") == b.canonicalize().expect("a folder")
}

/// The command runs as the user the member's node runs as, in that user's home directory, with the
/// environment of the member's node.
#[test]
fn the_command_runs_as_the_members_user_at_home_with_its_environment() {
    let mut pair = Pair::start();

    let output = pair.run(&["cwd", "env", MEMBER_VAR, "uid"]);

    assert_ran(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{stdout}");
    assert!(
        same_dir(Path::new(lines[0]), pair.there_home.path()),
        "ran in {}, not {}",
        lines[0],
        pair.there_home.path().display()
    );
    assert_eq!(lines[1], MEMBER_VALUE, "the member's node's environment");
    // The member's node runs as the user running these tests.
    #[cfg(unix)]
    {
        let uid = std::process::Command::new("id")
            .arg("-u")
            .output()
            .expect("run id -u");
        assert_eq!(lines[2], String::from_utf8_lossy(&uid.stdout).trim());
    }
}

/// What the command writes to stdout and stderr is written to `noos run`'s, unchanged.
#[test]
fn stdout_and_stderr_are_passed_on_unchanged() {
    let mut pair = Pair::start();
    let size = 1 << 20;

    let output = pair.run(&["out", "first", "err", "oops", "bytes", &size.to_string()]);

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stderr), "oops\n");
    let mut expected = b"first\n".to_vec();
    expected.extend((0..size).map(|i| u8::try_from(i % 251).expect("a byte")));
    assert!(
        output.stdout == expected,
        "stdout is the command's, byte for byte"
    );
}

/// What the command writes arrives while it still runs.
#[test]
fn output_arrives_as_the_command_writes_it() {
    let mut pair = Pair::start();

    let mut running = pair
        .run_command(&["out", "early", "err", "early too", "sleep", "60"])
        .spawn();

    assert_eq!(running.stdout_line(), "early");
    assert_eq!(running.stderr_line(), "early too");
    assert!(running.try_wait().is_none(), "the command is still running");
}

/// `noos run`'s stdin is the command's, and its end closes the command's stdin.
#[test]
fn stdin_is_passed_on_and_its_end_closes_the_commands() {
    let mut pair = Pair::start();
    let input: Vec<u8> = (0..300_000u32)
        .map(|i| u8::try_from(i % 256).expect("a byte"))
        .collect();

    let mut child = pair
        .run_command(&["cat", "out", "stdin ended"])
        .std_command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start noos run");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let sent = input.clone();
    let writer = std::thread::spawn(move || {
        stdin.write_all(&sent).expect("write stdin");
        // Dropped here: stdin ends.
    });
    let output = child.wait_with_output().expect("wait for noos run");
    writer.join().expect("the writer finished");

    assert_ran(&output);
    let mut expected = input;
    expected.extend(b"stdin ended\n");
    assert!(output.stdout == expected, "the command read stdin back");
}

/// `noos run` exits with the command's exit code.
#[test]
fn noos_run_exits_with_the_commands_exit_code() {
    let mut pair = Pair::start();

    for code in [0, 1, 3, 42, 254] {
        let output = pair.run(&["exit", &code.to_string()]);
        assert_eq!(output.status.code(), Some(code), "exit {code}");
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
    }
}

/// A command ended by signal N gives 128 + N.
#[cfg(unix)]
#[test]
fn a_command_ended_by_a_signal_gives_128_plus_its_number() {
    let mut pair = Pair::start();

    for (signal, code) in [(15, 143), (9, 137), (2, 130)] {
        let output = pair.run(&["signal", &signal.to_string()]);
        assert_eq!(output.status.code(), Some(code), "signal {signal}");
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
    }
}

/// A node in no network has no member to run a command on. That comes before the node not being a
/// member, which in no network nobody is.
#[test]
fn a_node_in_no_network_is_refused() {
    let mut run = Noos::new();

    let output = run
        .args(["run", STRANGER_HEX, "--"])
        .arg(test_run_program())
        .output()
        .expect("run noos run");

    assert_run_failure(&output, "this node is not in a network");
}

/// A node this node doesn't list as a member is refused, this node itself included.
#[test]
fn a_node_that_is_not_a_member_is_refused() {
    let mut pair = Pair::start();

    for node in [STRANGER_HEX.to_owned(), pair.here_id.to_string()] {
        let output = pair
            .here
            .reset_args()
            .args(["run", &node, "--"])
            .arg(test_run_program())
            .output()
            .expect("run noos run");
        assert_run_failure(&output, &format!("{node} is not a member of this network"));
    }
}

/// A member whose node is gone can't be reached.
#[test]
fn a_member_that_cannot_be_reached_is_reported() {
    let inviter = Inviter::spawn();
    let member = inviter.id();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    // A node of the test's own, so it gives up on a member sooner than a person's would.
    let node = LocalNode::in_dir_with(&home, |config| {
        config.ping_limit = Duration::from_secs(2);
    });
    node.join(&inviter);
    inviter.node().accept_runs(node.id());
    drop(inviter);

    let output = Noos::in_dir(&home)
        .args(["run", &member.to_string(), "--"])
        .arg(test_run_program())
        .output()
        .expect("run noos run");

    assert_run_failure(&output, &format!("could not reach {member}"));
}

/// A member that hasn't allowed this node refuses the run, and the command doesn't run.
#[test]
fn a_member_that_does_not_allow_this_node_refuses() {
    let mut pair = Pair::joined();
    let pid_file = pair.there_home.path().join("pid");
    let pid = pid_file.display().to_string();

    let output = pair.run(&["pid", &pid]);

    assert_run_failure(
        &output,
        &format!("{} does not accept noos run from this node", pair.there_id),
    );
    assert!(!pid_file.exists(), "the command did not run");
}

/// A member on a release from before `noos run` doesn't accept it: one such as 0.1.12, which
/// agrees its keys with X25519 alone, and one such as 0.1.15, which agrees them with
/// X25519MLKEM768 and doesn't say it refuses the protocol.
#[test]
fn a_member_on_an_older_release_does_not_accept_runs() {
    for post_quantum in [false, true] {
        let inviter = Inviter::spawn_with(|config| {
            config.withhold(noos_node::Shared::Runs);
            config.post_quantum = post_quantum;
        });
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let node = LocalNode::in_dir(&home);
        node.join(&inviter);

        let output = Noos::in_dir(&home)
            .args(["run", &inviter.id().to_string(), "--"])
            .arg(test_run_program())
            .output()
            .expect("run noos run");

        assert_run_failure(
            &output,
            &format!("{} does not accept noos run from this node", inviter.id()),
        );
    }
}

/// A node accepts runs only from members of its own network: a member this node lists, whose own
/// record doesn't list this node, refuses it, and logs nothing about a node that isn't its member.
#[test]
fn a_member_that_does_not_list_this_node_refuses() {
    let network = NetworkId::generate();
    let member_home = tempfile::tempdir().expect("the member's NOOS_HOME");
    seed_network_in(&member_home, network, &[]);
    let member = LocalNode::in_dir(&member_home);
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network_in(&home, network, &[member.addr()]);
    let _node = LocalNode::in_dir(&home);

    let output = Noos::in_dir(&home)
        .args(["run", &member.id().to_string(), "--"])
        .arg(test_run_program())
        .output()
        .expect("run noos run");

    assert_run_failure(
        &output,
        &format!("{} does not accept noos run from this node", member.id()),
    );
    assert_eq!(log_lines(member.config()), Vec::<String>::new());
}

/// A command the member can't start is reported by the program's name, as it was given.
#[test]
fn a_command_that_cannot_start_is_reported() {
    let mut pair = Pair::start();
    let missing = if cfg!(windows) {
        r"C:\no\such\program.exe"
    } else {
        "/no/such/program"
    };
    let there = pair.there_id.to_string();

    for program in [missing, "noos-no-such-program"] {
        let output = pair
            .here
            .reset_args()
            .args(["run", &there, "--", program, "an argument"])
            .output()
            .expect("run noos run");
        assert_run_failure(&output, &format!("{there} could not start {program}"));
    }
}

/// Usage errors exit 255 too: no `--`, no command, and a node that isn't a node ID in full or a
/// node's name.
#[test]
fn usage_errors_exit_255() {
    let prefix = STRANGER_HEX[..16].to_uppercase();
    let upper = STRANGER_HEX.to_uppercase();
    let cases: &[&[&str]] = &[
        &["run"],
        &["run", STRANGER_HEX],
        &["run", STRANGER_HEX, "--"],
        &["run", STRANGER_HEX, "uname"],
        &["run", &prefix, "--", "uname"],
        &["run", &upper, "--", "uname"],
        &["run", "not_a_node", "--", "uname"],
        &["run", "forge-", "--", "uname"],
        &["run", "--bogus", STRANGER_HEX, "--", "uname"],
    ];

    for args in cases {
        let output = Noos::new().args(*args).output().expect("run noos run");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(RUN_FAILURE),
            "`noos {}`: {stderr}",
            args.join(" ")
        );
        assert!(stderr.starts_with("error: "), "clap's format: {stderr}");
        assert_eq!(output.stdout, b"");
    }

    // `--help` is no error.
    Noos::new().args(["run", "--help"]).assert().success();
}

/// Whether process `pid` is still running.
#[cfg(unix)]
fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .expect("run kill -0")
        .success()
}

/// Wait for the command run with `steps` to write its pid to `file`, and return it.
fn pid_in(file: &Path) -> String {
    wait_until("the command to start", || {
        std::fs::read_to_string(file).is_ok_and(|pid| !pid.is_empty())
    });
    std::fs::read_to_string(file).expect("the pid")
}

/// Wait until `there` logs that the run it started ended, and return its exit code.
fn ended(pair: &Pair) -> String {
    let mut code = None;
    wait_until("the member to log the run's end", || {
        code = pair
            .there_log()
            .iter()
            .find(|line| line.split(' ').nth(2) == Some("ended"))
            .map(|line| line.split(' ').nth(4).unwrap_or_default().to_owned());
        code.is_some()
    });
    code.expect("an ended line")
}

/// Start a command on `there` that writes its pid and waits, and wait until it runs.
fn start_waiting(pair: &mut Pair) -> (Running, String) {
    let file = pair.there_home.path().join("pid");
    let file_arg = file.display().to_string();
    let mut running = pair
        .run_command(&["pid", &file_arg, "out", "waiting", "sleep", "60"])
        .spawn();
    assert_eq!(running.stdout_line(), "waiting");
    (running, pid_in(&file))
}

/// On Ctrl+C or SIGTERM, `noos run` stops the command on the member and exits 130 or 143.
#[cfg(unix)]
#[test]
fn a_signal_stops_the_command_and_exits_128_plus_its_number() {
    for (signal, code) in [("INT", 130), ("TERM", 143)] {
        let mut pair = Pair::start();
        let (mut running, pid) = start_waiting(&mut pair);

        running.signal(signal);

        assert_eq!(running.wait().code(), Some(code), "SIG{signal}");
        assert_eq!(running.stderr_text(), "", "SIG{signal}: said nothing");
        ended(&pair);
        assert!(!alive(&pid), "SIG{signal} stopped the command");
    }
}

/// A signal stops `noos run` even while it has more stdin to send than the command takes: a
/// command that never reads its stdin, fed far more than any buffer on the way holds.
#[cfg(unix)]
#[test]
fn a_signal_stops_a_run_whose_stdin_is_not_read() {
    use std::io::{BufRead, BufReader};

    let mut pair = Pair::start();
    let file = pair.there_home.path().join("pid");
    let file_arg = file.display().to_string();
    let mut child = pair
        .run_command(&["pid", &file_arg, "out", "waiting", "sleep", "60"])
        .std_command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start noos run");
    let mut stdin = child.stdin.take().expect("piped stdin");
    std::thread::spawn(move || {
        let chunk = vec![0u8; 1 << 20];
        // Until `noos run` is gone and its stdin with it.
        for _ in 0..512 {
            if stdin.write_all(&chunk).is_err() {
                return;
            }
        }
    });
    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut line = String::new();
    stdout.read_line(&mut line).expect("read a line");
    assert_eq!(line, "waiting\n");
    let pid = pid_in(&file);
    // Long enough for every buffer between here and the command to fill.
    std::thread::sleep(Duration::from_secs(2));

    crate::common::signal(child.id(), "TERM");

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll noos run") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("noos run was still running 10 seconds after SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(143));
    ended(&pair);
    assert!(!alive(&pid), "the command stopped");
}

/// A member that can't write its `runs.log` doesn't start the command at all, and says it couldn't
/// start it.
#[test]
fn a_member_that_cannot_write_its_runs_log_does_not_start_the_command() {
    let mut pair = Pair::start();
    // Something that can't be opened to append to, by anyone.
    std::fs::create_dir(pair.there.config().runs_log_path()).expect("a folder at runs.log");
    let pid_file = pair.there_home.path().join("pid");
    let pid = pid_file.display().to_string();

    let output = pair
        .run_command(&["pid", &pid])
        .output()
        .expect("run noos run");

    assert_run_failure(
        &output,
        &format!(
            "{} could not start {}",
            pair.there_id,
            test_run_program().display()
        ),
    );
    std::thread::sleep(Duration::from_millis(500));
    assert!(!pid_file.exists(), "the command never ran");
}

/// When the connection to the member is lost, `noos run` says so and exits 255, and the member's
/// command is stopped.
#[test]
fn a_lost_connection_is_reported_and_stops_the_command() {
    let mut pair = Pair::start();
    let (mut running, pid) = start_waiting(&mut pair);

    pair.there.reset_args().arg("stop").assert().success();

    assert_eq!(running.wait().code(), Some(RUN_FAILURE));
    assert_eq!(
        running.stderr_text(),
        format!(
            "noos: lost the connection to {}; the command was stopped\n",
            pair.there_id
        )
    );
    #[cfg(unix)]
    wait_until("the command to stop", || !alive(&pid));
    // Windows has no `kill -0` to ask with.
    #[cfg(not(unix))]
    drop(pid);
}

/// When the member's node stops during a run, it stops the command and logs the run's end: the
/// `ended` line with the run's ID, and the exit code of a command killed, 137 on Linux and macOS
/// and 1 on Windows.
#[test]
fn a_member_whose_node_stops_logs_the_end_of_its_run() {
    let mut pair = Pair::start();
    let (mut running, pid) = start_waiting(&mut pair);

    pair.there.reset_args().arg("stop").assert().success();
    assert_eq!(running.wait().code(), Some(RUN_FAILURE));

    let lines = pair.there_log();
    assert_eq!(lines.len(), 2, "{lines:#?}");
    let started: Vec<&str> = lines[0].splitn(5, ' ').collect();
    let ended: Vec<&str> = lines[1].split(' ').collect();
    assert_eq!(started[2], "started", "{}", lines[0]);
    assert_eq!(
        ended[1..],
        [
            started[1],
            "ended",
            started[3],
            if cfg!(windows) { "1" } else { "137" }
        ],
        "{}",
        lines[1]
    );
    #[cfg(unix)]
    assert!(!alive(&pid), "the command stopped");
    // Windows has no `kill -0` to ask with.
    #[cfg(not(unix))]
    drop(pid);
}

/// When the member loses the connection to the node that ran the command, it stops the command.
#[test]
fn the_member_stops_the_command_when_the_connection_is_lost() {
    let mut pair = Pair::start();
    let (_running, pid) = start_waiting(&mut pair);

    pair.here.reset_args().arg("stop").assert().success();

    ended(&pair);
    #[cfg(unix)]
    assert!(!alive(&pid), "the command stopped");
    // Windows has no `kill -0` to ask with.
    #[cfg(not(unix))]
    drop(pid);
}

/// Seconds since 1970 of a time written `YYYY-MM-DDTHH:MM:SSZ`, which is RFC 3339 in UTC with
/// whole seconds, or `None` for anything else.
fn rfc3339_seconds(time: &str) -> Option<i64> {
    let bytes = time.as_bytes();
    let shape = bytes.len() == 20
        && bytes.iter().enumerate().all(|(at, b)| match at {
            4 | 7 => *b == b'-',
            10 => *b == b'T',
            13 | 16 => *b == b':',
            19 => *b == b'Z',
            _ => b.is_ascii_digit(),
        });
    if !shape {
        return None;
    }
    let number = |range: std::ops::Range<usize>| time[range].parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);

    // Days since 1970 of a date in the Gregorian calendar.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let of_cycle = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    let days = era * 146_097 + of_cycle - 719_468;

    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// The time a line was written: RFC 3339 in UTC, close to now.
fn assert_recent(time: &str) {
    let seconds = rfc3339_seconds(time)
        .unwrap_or_else(|| panic!("{time:?} is not RFC 3339 in UTC with whole seconds"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_secs()
        .cast_signed();
    assert!((now - seconds).abs() < 300, "{time} is not now");
}

/// A command as `runs.log` writes it: a JSON array of the program and its arguments.
fn command_of(json: &str) -> Vec<String> {
    serde_json::from_str(json).unwrap_or_else(|err| panic!("{json:?} is not a JSON array: {err}"))
}

/// The program `noos-test-run` and `steps`, as `runs.log` should name them.
fn logged(steps: &[&str]) -> Vec<String> {
    let mut command = vec![test_run_program().display().to_string()];
    command.extend(steps.iter().map(std::string::ToString::to_string));
    command
}

/// A run's lines: started, with a run ID of 16 lowercase hex characters and the command, then
/// ended, with the same ID and the exit code, each with the time and the member that asked.
#[test]
fn runs_log_has_a_line_when_a_run_starts_and_one_when_it_ends() {
    let mut pair = Pair::start();
    let steps = ["out", "two words", "exit", "3"];

    let output = pair.run(&steps);
    assert_eq!(output.status.code(), Some(3));

    let lines = pair.there_log();
    assert_eq!(lines.len(), 2, "{lines:#?}");
    let (time, rest) = lines[0].split_once(' ').expect("a time");
    assert_recent(time);
    let (node, rest) = rest.split_once(' ').expect("a node");
    assert_eq!(node, pair.here_id.to_string());
    let rest = rest.strip_prefix("started ").expect("started");
    let (run_id, command) = rest.split_once(' ').expect("a run ID");
    assert_eq!(run_id.len(), 16, "{run_id}");
    assert!(
        run_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{run_id} is lowercase hex"
    );
    assert_eq!(command_of(command), logged(&steps));

    let parts: Vec<&str> = lines[1].split(' ').collect();
    assert_eq!(parts.len(), 5, "{}", lines[1]);
    assert_recent(parts[0]);
    assert_eq!(
        parts[1..],
        [&pair.here_id.to_string(), "ended", run_id, "3"]
    );
}

/// A refused run is one line, with the command it would have run.
#[test]
fn runs_log_has_a_line_when_a_run_is_refused() {
    let mut pair = Pair::joined();
    let steps = ["out", "refused"];

    let output = pair.run(&steps);
    assert_eq!(output.status.code(), Some(RUN_FAILURE));

    let lines = pair.there_log();
    assert_eq!(lines.len(), 1, "{lines:#?}");
    let parts: Vec<&str> = lines[0].splitn(4, ' ').collect();
    assert_recent(parts[0]);
    assert_eq!(parts[1..3], [&pair.here_id.to_string(), "refused"]);
    assert_eq!(command_of(parts[3]), logged(&steps));
}

/// Every run has an ID of its own, and the log is appended to, across restarts too.
#[test]
fn runs_log_is_appended_to_and_never_shortened() {
    let mut pair = Pair::start();

    assert_eq!(pair.run(&["exit", "0"]).status.code(), Some(0));
    let first = pair.there_log();
    assert_eq!(first.len(), 2);

    pair.there.reset_args().arg("stop").assert().success();
    pair.there.reset_args().arg("start").assert().success();
    assert_eq!(pair.run(&["exit", "1"]).status.code(), Some(1));

    let lines = pair.there_log();
    assert_eq!(lines.len(), 4, "{lines:#?}");
    assert_eq!(lines[..2], first[..], "the earlier lines are kept");
    let id = |line: &str| line.split(' ').nth(3).expect("a run ID").to_owned();
    assert_ne!(id(&lines[0]), id(&lines[2]), "each run has its own ID");
    assert_eq!(id(&lines[2]), id(&lines[3]));
    assert!(lines[3].ends_with(" 1"), "{}", lines[3]);
}

/// The log is readable and writable only by the user the node runs as.
#[cfg(unix)]
#[test]
fn runs_log_is_private_to_the_nodes_user() {
    use std::os::unix::fs::PermissionsExt;

    let mut pair = Pair::start();
    assert_eq!(pair.run(&["exit", "0"]).status.code(), Some(0));

    let mode = std::fs::metadata(pair.there.config().runs_log_path())
        .expect("runs.log")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "mode {mode:o}");
}

/// An argument that isn't UTF-8 is logged with each byte that isn't part of UTF-8 as U+FFFD.
#[cfg(unix)]
#[test]
fn runs_log_writes_bytes_that_are_not_utf8_as_replacement_characters() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let mut pair = Pair::start();
    let odd = OsString::from_vec(vec![b'f', 0xff, b'o']);
    let output = pair
        .run_command(&["args"])
        .arg(&odd)
        .output()
        .expect("run noos run");
    assert_eq!(output.status.code(), Some(0));

    let lines = pair.there_log();
    let command = lines[0].splitn(5, ' ').nth(4).expect("a command");
    assert_eq!(command_of(command), logged(&["args", "f\u{fffd}o"]));
}
