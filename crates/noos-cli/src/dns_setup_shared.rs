use std::{
    io::{self, Write as _},
    net::IpAddr,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

use tokio::{
    runtime::Runtime,
    signal::unix::{SignalKind, signal},
};

#[cfg(target_os = "macos")]
use std::net::{Ipv4Addr, SocketAddr};

use noos_node::{DNS_INTERFACE, DNS_SETUP_LINUX_INTERFACE_FILE, DnsAddress};
#[cfg(target_os = "macos")]
use noos_node::{DNS_SETUP_FIRST_PORT, DNS_SETUP_LAST_PORT};

pub const ENV_TEST_DNS_SETUP_FAIL: &str = "NOOS_TEST_DNS_SETUP_FAIL";

pub const ENV_TEST_DNS_SETUP_BOOT: &str = "NOOS_TEST_DNS_SETUP_BOOT";

pub const ENV_TEST_DNS_SETUP_WAIT: &str = "NOOS_TEST_DNS_SETUP_WAIT";

pub(crate) const SETTLE_LIMIT: Duration = Duration::from_secs(10);

pub(crate) const REPORT: &str = "noos-dns-machine-work: ";

pub(crate) fn sudo(args: &[&str]) -> io::Result<Command> {
    let exe = std::env::current_exe()?;
    let mut command = Command::new("sudo");
    for key in [
        ENV_TEST_DNS_SETUP_FAIL,
        ENV_TEST_DNS_SETUP_BOOT,
        ENV_TEST_DNS_SETUP_WAIT,
    ] {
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

#[cfg(target_os = "macos")]
pub(crate) fn pick_ports(count: u16) -> io::Result<(u16, tokio::net::TcpSocket)> {
    let mut first = DNS_SETUP_FIRST_PORT;
    let mut port = first;
    loop {
        if port > DNS_SETUP_LAST_PORT {
            return Err(no_free_ports(count));
        }
        match reserve(port)? {
            Some(socket) if port - first + 1 == count => return Ok((first, socket)),
            Some(_) => port += 1,
            None => {
                port += 1;
                first = port;
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn reserve(port: u16) -> io::Result<Option<tokio::net::TcpSocket>> {
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.set_reuseaddr(false)?;
    Ok(socket
        .bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
        .is_ok()
        .then_some(socket))
}

#[cfg(target_os = "macos")]
fn no_free_ports(count: u16) -> io::Error {
    io::Error::other(if count == 1 {
        format!(
            "every port from {DNS_SETUP_FIRST_PORT} to {DNS_SETUP_LAST_PORT} has a program \
             listening on it, and the connections to the setup addresses need one that doesn't"
        )
    } else {
        format!(
            "the ports from {DNS_SETUP_FIRST_PORT} to {DNS_SETUP_LAST_PORT} have no {count} in a \
             row without a program listening on them, which the connections to the setup \
             addresses need"
        )
    })
}

pub(crate) fn checked(program: &str, args: &[&str]) -> io::Result<String> {
    checked_output(program, args).map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(target_os = "macos")]
pub(crate) fn checked_stderr(program: &str, args: &[&str]) -> io::Result<String> {
    checked_output(program, args).map(|output| String::from_utf8_lossy(&output.stderr).into_owned())
}

fn checked_output(program: &str, args: &[&str]) -> io::Result<std::process::Output> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(output)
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

#[cfg(target_os = "macos")]
pub(crate) fn setup_with_home(
    runtime: &Runtime,
    address: &DnsAddress,
    port_file: &str,
    left: &str,
    home: &Path,
) -> io::Result<()> {
    setup_inner(runtime, address, port_file, left, Some(home))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn setup_inner(
    runtime: &Runtime,
    address: &DnsAddress,
    port_file: &str,
    left: &str,
    home: Option<&Path>,
) -> io::Result<()> {
    let at = address
        .socket_addrs()
        .into_iter()
        .next()
        .expect("a DnsAddress stands for an address");
    let nameserver = at.ip().to_string();
    let port = at.port().to_string();
    let mut args = vec!["dns", "setup", "--apply", &nameserver, &port];
    let home = home.map(|home| home.to_string_lossy());
    if let Some(home) = home.as_deref() {
        args.push("--home");
        args.push(home);
    }
    run(runtime, sudo(&args)?, "setup")?;
    let interface = port_file == DNS_SETUP_LINUX_INTERFACE_FILE;
    match std::fs::read_to_string(port_file) {
        Ok(text)
            if interface
                && text
                    .lines()
                    .any(|line| line == format!("interface {DNS_INTERFACE}")) =>
        {
            Ok(())
        }
        Ok(text) if !interface && text.trim().parse::<u16>().is_ok() => Ok(()),
        Ok(text) => Err(io::Error::other(if interface {
            format!("{port_file} has no interface: {:?}; {left}", text.trim())
        } else {
            format!("{port_file} has no port: {:?}; {left}", text.trim())
        })),
        Err(err) => Err(io::Error::other(format!("{port_file}: {err}; {left}"))),
    }
}

pub fn remove(runtime: &Runtime) -> io::Result<()> {
    run(runtime, sudo(&["dns", "remove", "--apply"])?, "remove")
}

fn applied(nameserver: Option<&str>, port: Option<u16>) -> Result<(IpAddr, u16), Failure> {
    let (Some(nameserver), Some(port)) = (nameserver, port) else {
        return Err(io::Error::other(
            "noos dns setup --apply takes a nameserver and a port",
        ))
        .at(false);
    };
    let nameserver: IpAddr = nameserver
        .parse()
        .map_err(|_| io::Error::other(format!("{nameserver} is not a numeric address")))
        .at(false)?;
    Ok((nameserver, port))
}

pub(crate) fn exit_if_boot_failed(result: io::Result<()>) {
    if let Err(err) = result {
        eprintln!("noos: noos dns setup --boot: {err}");
        std::process::exit(1);
    }
}

pub(crate) fn read_state<S>(path: &Path, parse: impl FnOnce(&str) -> S) -> io::Result<Option<S>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(parse(&text))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

pub(crate) trait StateLines: Default {
    fn take(&mut self, key: &str, value: &str);

    fn from_text(text: &str) -> Self {
        let mut state = Self::default();
        for line in text.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            state.take(key, value);
        }
        state
    }
}

pub(crate) fn apply(
    nameserver: Option<&str>,
    port: Option<u16>,
    left: &str,
    work: impl FnOnce(IpAddr, u16) -> Result<(), Failure>,
) {
    let worked = applied(nameserver, port).and_then(|(nameserver, port)| work(nameserver, port));
    report(&worked, left);
}

pub(crate) fn install_as_root(exe: &Path, helper: &str) -> io::Result<()> {
    let temp = Path::new(helper).with_extension("new");
    std::fs::copy(exe, &temp)?;
    std::os::unix::fs::chown(&temp, Some(0), Some(0))?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&temp, helper)
}

pub(crate) fn write_with_mode(path: &Path, text: &str, mode: u32) -> io::Result<()> {
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, text)?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&temp, path)
}

pub(crate) fn lock_at(
    path: &Path,
    make_state_dir: impl Fn() -> io::Result<()>,
) -> io::Result<std::fs::File> {
    use std::os::unix::fs::MetadataExt;
    loop {
        make_state_dir()?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        file.lock()?;
        let held = file.metadata()?;
        match std::fs::metadata(path) {
            Ok(there) if there.dev() == held.dev() && there.ino() == held.ino() => {
                return Ok(file);
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn feed(program: &str, args: &[&str], input: &str) -> io::Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .expect("a piped stdin")
        .write_all(input.as_bytes())?;
    let output = child.wait_with_output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(failed(program, args, &output.stderr))
    }
}
