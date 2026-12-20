//! What `noos dns setup` and `noos dns remove`'s machine work shares on the two Unix platforms:
//! the machinery both platforms' machine work runs on — reporting how it ended on its stdout,
//! `sudo` and its refusal, the failing step of [`ENV_TEST_DNS_SETUP_FAIL`], running the system's
//! tools, and the port the rules for the ports pick. The Mac's machine work is in the
//! `dns_setup` module, the Linux's in `dns_setup_linux`.

use std::{
    io::{self, Write as _},
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

use tokio::{
    runtime::Runtime,
    signal::unix::{SignalKind, signal},
};

use noos_node::{DNS_SETUP_FIRST_PORT, DNS_SETUP_LAST_PORT};

/// Makes the machine work fail at the step it names, as if that step's system tool had failed. On
/// a Mac the steps are `resolver`, `addresses`, `firewall`, `job`, `check`, `pf-show` and
/// `redirect`; on Linux, `resolver`, `firewall` and `unit`. Only for tests, which can't make a
/// system tool fail otherwise. `sudo` passes it on as `sudo NOOS_TEST_DNS_SETUP_FAIL=<step> ...`.
pub const ENV_TEST_DNS_SETUP_FAIL: &str = "NOOS_TEST_DNS_SETUP_FAIL";

/// Makes the machine work take its value for the boot it runs in, rather than what `sysctl
/// kern.bootsessionuuid` shows, so a test can act as if the Mac had restarted. Only for tests, and
/// only on a Mac; `sudo` passes it on as [`ENV_TEST_DNS_SETUP_FAIL`] is.
pub const ENV_TEST_DNS_SETUP_BOOT: &str = "NOOS_TEST_DNS_SETUP_BOOT";

/// How long the machine work waits for the system's resolver to show what it left of it, and for
/// a connection through the rules to arrive.
pub(crate) const SETTLE_LIMIT: Duration = Duration::from_secs(10);

/// What starts the line the machine work reports how it ended with, on its stdout.
pub(crate) const REPORT: &str = "noos-dns-machine-work: ";

/// `sudo`, the one first on `PATH`, running this same program with `args`.
pub(crate) fn sudo(args: &[&str]) -> io::Result<Command> {
    let exe = std::env::current_exe()?;
    let mut command = Command::new("sudo");
    for key in [ENV_TEST_DNS_SETUP_FAIL, ENV_TEST_DNS_SETUP_BOOT] {
        if let Some(value) = std::env::var_os(key).filter(|value| !value.is_empty()) {
            command.arg(format!("{key}={}", value.to_string_lossy()));
        }
    }
    command.arg(exe).args(args);
    Ok(command)
}

/// Run `command`, a `sudo`, with the terminal for its prompt, and read how the machine work under
/// it ended: done, the error it reported, or, when it reported nothing, a refusal of
/// administrator rights. What `sudo` says on stderr is left out.
///
/// Ctrl+C at `sudo`'s prompt interrupts every process in the terminal's foreground group, this
/// one too: `sudo` takes it as a cancel and exits, while this one, which would end at once by
/// default, keeps waiting for it, so it can report the refusal. From here on, an interrupt
/// reaches this process only as a notice it doesn't act on.
pub(crate) fn run(runtime: &Runtime, mut command: Command, action: &str) -> io::Result<()> {
    let _interrupts = {
        let _entered = runtime.enter();
        signal(SignalKind::interrupt())?
    };
    let output = command
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let reported = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(REPORT));
    match reported {
        Some("done") if output.status.success() => Ok(()),
        Some(report) if report.starts_with("error: ") => Err(io::Error::other(
            report.trim_start_matches("error: ").to_owned(),
        )),
        _ => Err(io::Error::other(format!(
            "noos dns {action} needs administrator rights"
        ))),
    }
}

/// Report how the machine work ended, on stdout, for the user's command, and end with exit 1 when
/// it failed. `left` says what a failure after a change leaves, and what to run.
pub(crate) fn report(result: &Result<(), Failure>, left: &str) {
    let line = match result {
        Ok(()) => format!("{REPORT}done"),
        Err(Failure { error, changed }) if *changed => format!("{REPORT}error: {error}; {left}"),
        Err(Failure { error, .. }) => format!("{REPORT}error: {error}"),
    };
    let mut stdout = io::stdout();
    let _ = writeln!(stdout, "{}", line.replace('\n', " "));
    let _ = stdout.flush();
    if result.is_err() {
        std::process::exit(1);
    }
}

/// A step of the machine work that failed, and whether anything was changed before it.
pub(crate) struct Failure {
    pub(crate) error: io::Error,
    pub(crate) changed: bool,
}

/// Mark `result` as a failure after a change, or before any.
pub(crate) trait Step<T> {
    fn at(self, changed: bool) -> Result<T, Failure>;
}

impl<T> Step<T> for io::Result<T> {
    fn at(self, changed: bool) -> Result<T, Failure> {
        self.map_err(|error| Failure { error, changed })
    }
}

/// Fail as `step`'s system tool would, when [`ENV_TEST_DNS_SETUP_FAIL`] names it.
pub(crate) fn fail_point(step: &str) -> io::Result<()> {
    if fails(step) {
        Err(io::Error::other(format!(
            "the {step} step failed, as {ENV_TEST_DNS_SETUP_FAIL} asks"
        )))
    } else {
        Ok(())
    }
}

/// Whether [`ENV_TEST_DNS_SETUP_FAIL`] names `step`, for tests only.
pub(crate) fn fails(step: &str) -> bool {
    std::env::var(ENV_TEST_DNS_SETUP_FAIL).is_ok_and(|named| named == step)
}

/// The first port from [`DNS_SETUP_FIRST_PORT`] to [`DNS_SETUP_LAST_PORT`] this can bind on every
/// address without `SO_REUSEADDR`, which no program listens on then, on any address. It returns
/// the bound socket too, which holds the port until the work is done with it. That socket doesn't
/// listen, so no program can connect to it.
///
/// The port the node listens on for an earlier setup isn't free, so a setup run again picks
/// another, and the node moves to it once the port file says so.
pub(crate) fn pick_port() -> io::Result<(u16, tokio::net::TcpSocket)> {
    for port in DNS_SETUP_FIRST_PORT..=DNS_SETUP_LAST_PORT {
        // A socket of its own, rather than `TcpListener::bind`, which sets `SO_REUSEADDR`: with
        // it, macOS lets a socket on every address share the port with one on an address, so the
        // probe would miss the listeners on the addresses.
        let socket = tokio::net::TcpSocket::new_v4()?;
        socket.set_reuseaddr(false)?;
        if socket
            .bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
            .is_ok()
        {
            return Ok((port, socket));
        }
    }
    Err(io::Error::other(format!(
        "every port from {DNS_SETUP_FIRST_PORT} to {DNS_SETUP_LAST_PORT} has a program listening \
         on it, and the connections to the setup addresses need one that doesn't"
    )))
}

/// Run `program` with `args` and return its stdout, or fail, saying what it said on stderr, when
/// it doesn't exit 0. Nothing it says is printed.
pub(crate) fn checked(program: &str, args: &[&str]) -> io::Result<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(failed(program, args, &output.stderr))
    }
}

/// The error of `program` with `args` failing, with what it said on stderr, on one line.
pub(crate) fn failed(program: &str, args: &[&str], stderr: &[u8]) -> io::Error {
    let stderr = String::from_utf8_lossy(stderr);
    let said = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    let command = std::iter::once(program)
        .chain(args.iter().copied())
        .collect::<Vec<_>>()
        .join(" ");
    if said.is_empty() {
        io::Error::other(format!("`{command}` failed"))
    } else {
        io::Error::other(format!("`{command}` failed: {said}"))
    }
}

/// Remove `path`; one that isn't there is removed already.
pub(crate) fn remove_file(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io::Error::other(format!("{}: {err}", path.display()))),
    }
}
