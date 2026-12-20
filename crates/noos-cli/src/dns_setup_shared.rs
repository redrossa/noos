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

pub const ENV_TEST_DNS_SETUP_FAIL: &str = "NOOS_TEST_DNS_SETUP_FAIL";

pub const ENV_TEST_DNS_SETUP_BOOT: &str = "NOOS_TEST_DNS_SETUP_BOOT";

pub(crate) const SETTLE_LIMIT: Duration = Duration::from_secs(10);

pub(crate) const REPORT: &str = "noos-dns-machine-work: ";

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

pub(crate) struct Failure {
    pub(crate) error: io::Error,
    pub(crate) changed: bool,
}

pub(crate) trait Step<T> {
    fn at(self, changed: bool) -> Result<T, Failure>;
}

impl<T> Step<T> for io::Result<T> {
    fn at(self, changed: bool) -> Result<T, Failure> {
        self.map_err(|error| Failure { error, changed })
    }
}

pub(crate) fn fail_point(step: &str) -> io::Result<()> {
    if fails(step) {
        Err(io::Error::other(format!(
            "the {step} step failed, as {ENV_TEST_DNS_SETUP_FAIL} asks"
        )))
    } else {
        Ok(())
    }
}

pub(crate) fn fails(step: &str) -> bool {
    std::env::var(ENV_TEST_DNS_SETUP_FAIL).is_ok_and(|named| named == step)
}

pub(crate) fn pick_port() -> io::Result<(u16, tokio::net::TcpSocket)> {
    for port in DNS_SETUP_FIRST_PORT..=DNS_SETUP_LAST_PORT {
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

pub(crate) fn remove_file(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io::Error::other(format!("{}: {err}", path.display()))),
    }
}
