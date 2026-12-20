//! `noos dns setup` and `noos dns remove` on Linux: the device set up to reach the network's
//! services by name, at any port, in any program, and set back.
//!
//! These tests change the device: the setup sends the lookups of `.noos` names through
//! systemd-resolved, adds the nftables table `ip noos` and installs the systemd unit
//! `noos-dns.service`, and the removal takes them all away again. So they need `sudo` without a
//! password, systemd-resolved running and `nft` installed, as CI's Linux runners have, with
//! nftables installed where the runner lacks it. Without them they say so on stderr and check
//! nothing, except on CI (`CI` set, as GitHub Actions sets it), where they fail instead. A device
//! that has anything `noos dns setup` sets up already, such as a person's own setup, is refused the
//! same way: the tests never take away what they didn't make. What they make, they take away
//! again: only that.
//!
//! They are a test binary of their own, rather than part of `tests/cli`, because what they change
//! is the whole device's: cargo runs one test binary at a time, so the `noos dns` tests there,
//! which listen on `127.77.x.x` addresses, never see a device half set up. Here, each test holds
//! [`Machine`] for as long as it runs, so they run one at a time too, and each one puts the device
//! back as it found it when it ends, whether it passed or not.
//!
//! Every node is the `noos` binary's, in a data directory of its own, in local network mode, and
//! answers DNS queries on `127.0.0.1` at a port of its own, `NOOS_DNS_ADDRESS`. Lookups are made
//! as programs make them: by `curl` and `ssh`, by `getent`, which asks the system's resolver as
//! every program does, and by `resolvectl query`, systemd-resolved's own.
//!
//! The servers behind the names ([`Http`]) are HTTP servers on `127.0.0.1` that answer every
//! request with their label.
//!
//! Choices the issue leaves open, made here, as on a Mac where there is one:
//!
//! - `noos dns setup` starts the node when none is running, as `noos dns on` does;
//! - while the node can't answer on its DNS address, such as when the port is in use, `noos dns
//!   setup` succeeds all the same and points lookups there, as `noos dns on` succeeds then, and
//!   lookups work once the node answers;
//! - the ports of every address of the `noos dns` range reach the node, `127.77.0.1` to
//!   `127.77.255.254`: Linux has them all on its loopback already, so unlike a Mac, a name above
//!   `127.77.0.254` is reached at any port too;
//! - a connection to a port of an address no name has reaches nothing: no program listens there;
//! - a name whose ports reach the node through the setup shows `listening` in `noos dns` when the
//!   node takes its connections, whether or not the node could listen at the name's own port, such
//!   as a port below 1024, which an unprivileged node can't: a connection to that port reaches it
//!   all the same;
//! - the connections to any port of a name's address reach one port of that address, the first
//!   from 40000 to 40999 that no program listens on, on any address, when the setup runs, as on a
//!   Mac, and no other program's listener gets them, nor any bytes from the setup;
//! - the firewall rules for the ports are in the nftables table `ip noos`, of their own; every
//!   other table stays as it was, and so do the kernel's settings `route_localnet` and
//!   `ip_forward`;
//! - the lookups of `.noos` names keep going to the node across a reboot, as well as across a
//!   restart of systemd-resolved; the tests act out a boot by taking the table `ip noos` away and
//!   starting `noos-dns.service` again, after restarting systemd-resolved;
//! - what `noos-dns.service` runs is a program only root can change, which works after the noos
//!   the user ran is gone;
//! - `sudo` is the one first on `PATH`, so the tests of a refused `sudo` put a stub there;
//! - on a device that isn't set up, `noos dns remove` does nothing at all: it asks for no rights
//!   and starts no node;
//! - a step of the machine work that fails fails the command with its own error, which says what
//!   is left and to run `noos dns remove`. `NOOS_TEST_DNS_SETUP_FAIL`, for tests only, as on a
//!   Mac, makes a step of `noos dns setup` fail as if its system tool had: `resolver`, `firewall`
//!   or `unit`, which run in that order, with the error `the <step> step failed, as
//!   NOOS_TEST_DNS_SETUP_FAIL asks`;
//! - when the node can't start after the machine work, `noos dns setup` and `noos dns remove` say
//!   what is left and what to run, as on a Mac, with `this device` for `this Mac`.

#![cfg(target_os = "linux")]

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::unix::fs::{MetadataExt, PermissionsExt},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU16, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

/// The systemd unit that sets up the ports reaching the node at boot.
const UNIT: &str = "noos-dns.service";

/// The nftables table the setup's rules are in, as `nft list ruleset` heads it.
const TABLE: &str = "table ip noos";

/// How long a test waits for something to happen after the command that causes it, and for bytes
/// to arrive.
const WAIT: Duration = Duration::from_secs(10);

/// How long one attempt to reach something waits, so a test tries again within [`WAIT`].
const ATTEMPT: Duration = Duration::from_secs(2);

/// The first address `noos dns` gives a name.
const FIRST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

/// The message of a refused `sudo`, for `noos dns <action>`.
fn needs_rights(action: &str) -> String {
    format!("noos: noos dns {action} needs administrator rights\n")
}

fn on_ci() -> bool {
    std::env::var_os("CI").is_some_and(|value| !value.is_empty())
}

// --- Commands on the device -------------------------------------------------------------------

/// Run `program` with `args`, and return whether it exited 0 and its stdout. Its stderr is left
/// out.
fn run(program: &str, args: &[&str]) -> (bool, String) {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .unwrap_or_else(|err| panic!("run {program}: {err}"));
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// `run`, as root, through `sudo -n`: never asking for a password.
fn sudo(args: &[&str]) -> (bool, String) {
    let mut all = vec!["-n"];
    all.extend_from_slice(args);
    run("sudo", &all)
}

/// Restart systemd-resolved, as root, and return whether it's running again.
///
/// The tests restart it many times in quick succession, through each setup and removal, which
/// systemd's start rate limit (by default 5 starts in 10 seconds) would refuse. Resetting the unit's
/// failed state first sets that limit's count back to zero, so the restart is the test's to make.
fn restart_resolved() -> bool {
    sudo(&["systemctl", "reset-failed", "systemd-resolved.service"]);
    sudo(&["systemctl", "restart", "systemd-resolved.service"]).0
}

/// Whether `sudo` is there, and runs a command as root without asking for a password.
fn sudo_works() -> bool {
    Command::new("sudo")
        .args(["-n", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether systemd-resolved is running.
fn resolved_running() -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", "systemd-resolved.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether `nft` is installed, as root finds it.
fn has_nft() -> bool {
    sudo(&["nft", "--version"]).0
}

/// The whole nftables ruleset, without counters and other state, as `nft -s list ruleset` shows it.
fn ruleset() -> String {
    sudo(&["nft", "-s", "list", "ruleset"]).1
}

/// The tables of `ruleset`, by the line that heads each, such as `table ip noos`, with all their
/// lines.
fn tables(ruleset: &str) -> BTreeMap<String, String> {
    let mut tables = BTreeMap::new();
    let mut current: Option<(String, String)> = None;
    for line in ruleset.lines() {
        if let Some(head) = line.strip_prefix("table ") {
            let head = format!("table {}", head.trim_end_matches('{').trim());
            current = Some((head, String::new()));
        }
        if let Some((_, text)) = current.as_mut() {
            text.push_str(line);
            text.push('\n');
        }
        if line == "}"
            && let Some((head, text)) = current.take()
        {
            tables.insert(head, text);
        }
    }
    tables
}

/// Whether the table `ip noos` is there.
fn has_table() -> bool {
    tables(&ruleset()).contains_key(TABLE)
}

/// What systemd says of the unit's `property`, as `systemctl show -p <property> --value` shows it.
fn unit_property(property: &str) -> String {
    run("systemctl", &["show", "-p", property, "--value", UNIT])
        .1
        .trim()
        .to_owned()
}

/// Whether systemd knows the unit, from a unit file.
fn unit_known() -> bool {
    unit_property("LoadState") != "not-found"
}

/// What `systemctl is-enabled noos-dns.service` prints, and whether it exited 0.
fn unit_enabled() -> (bool, String) {
    run("systemctl", &["is-enabled", UNIT])
}

/// The program the unit's `ExecStart` runs, from `systemctl show`.
fn unit_program() -> Option<PathBuf> {
    let shown = unit_property("ExecStart");
    let rest = shown.split("path=").nth(1)?;
    let path = rest.split([' ', ';']).next()?.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// The IPv4 addresses systemd-resolved gives `name`, asked afresh, as `resolvectl query` shows
/// them.
fn looked_up(name: &str) -> Vec<Ipv4Addr> {
    let (_, shown) = run(
        "resolvectl",
        &["query", "--legend=no", "--cache=no", "-4", name],
    );
    let mut found = Vec::new();
    for line in shown.lines() {
        let line = line.split(" --").next().unwrap_or_default();
        let line = line
            .trim()
            .strip_prefix(&format!("{name}:"))
            .unwrap_or(line);
        found.extend(
            line.split_whitespace()
                .filter_map(|word| word.parse::<Ipv4Addr>().ok()),
        );
    }
    found
}

/// Wait up to 10 seconds for systemd-resolved, asked afresh, to give `name` exactly `address`.
#[track_caller]
fn until_looked_up(name: &str, address: Ipv4Addr) {
    let deadline = Instant::now() + WAIT;
    loop {
        let found = looked_up(name);
        if found == [address] {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`resolvectl query --cache=no -4 {name}` shows {found:?}, not {address}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// Wait up to 10 seconds for `resolvectl query <name>`, as a person runs it, to show `address` for
/// it, on its first line: `<name>: <address>`, with what it says of where the answer came from
/// after ` --`.
#[track_caller]
fn until_resolvectl_shows(name: &str, address: Ipv4Addr) {
    let expected = format!("{name}: {address}");
    let deadline = Instant::now() + WAIT;
    loop {
        let (ok, shown) = run("resolvectl", &["query", name]);
        let first = shown
            .lines()
            .next()
            .unwrap_or_default()
            .split(" --")
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if ok && first == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`resolvectl query {name}` printed:\n{shown}\nexpected its first line to be {expected:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// The IPv4 addresses programs get for `name`, as `getent ahostsv4` shows them, in its order,
/// each once.
fn getent(name: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for line in run("getent", &["ahostsv4", name]).1.lines() {
        if let Some(address) = line.split_whitespace().next()
            && !found.iter().any(|seen| seen == address)
        {
            found.push(address.to_owned());
        }
    }
    found
}

/// What `curl` printed for `url`, or `None` when it failed, within [`ATTEMPT`].
fn curl(url: &str) -> Option<String> {
    let output = Command::new("curl")
        .args(["-sS", "--max-time", "2", url])
        .stdin(Stdio::null())
        .output()
        .expect("run curl");
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Wait up to 10 seconds for `curl <url>` to print `label`, what the server behind it says.
#[track_caller]
fn until_curl(url: &str, label: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let got = curl(url);
        if got.as_deref() == Some(label) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`curl {url}` printed {got:?}, not {label:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// Wait up to 10 seconds for an HTTP request to `addr` itself to be answered with `label`.
#[track_caller]
fn until_answered(addr: SocketAddr, label: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let got = get(addr);
        if got.as_deref() == Ok(label) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "a request to {addr} got {got:?}, not {label:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// The body of the answer to an HTTP request to `addr`, or what went wrong.
fn get(addr: SocketAddr) -> Result<String, String> {
    let mut stream = TcpStream::connect_timeout(&addr, ATTEMPT).map_err(|err| err.to_string())?;
    stream
        .set_read_timeout(Some(ATTEMPT))
        .map_err(|err| err.to_string())?;
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
        .map_err(|err| err.to_string())?;
    let mut answer = Vec::new();
    stream
        .read_to_end(&mut answer)
        .map_err(|err| err.to_string())?;
    let answer = String::from_utf8_lossy(&answer).into_owned();
    match answer.split_once("\r\n\r\n") {
        Some((_, body)) => Ok(body.to_owned()),
        None => Err(format!("not an HTTP answer: {answer:?}")),
    }
}

/// Expect a connection to `addr` to be made, and then closed without any bytes.
#[track_caller]
fn closed_without_any_bytes(addr: SocketAddr) {
    let mut stream = TcpStream::connect_timeout(&addr, WAIT)
        .unwrap_or_else(|err| panic!("a connection to {addr} is made: {err}"));
    stream.set_read_timeout(Some(WAIT)).expect("a read timeout");
    let mut got = Vec::new();
    stream
        .read_to_end(&mut got)
        .unwrap_or_else(|err| panic!("the connection to {addr} is closed: {err}"));
    assert_eq!(
        got, b"",
        "the connection to {addr} is closed without any bytes"
    );
}

/// Whether a connection to `addr` is made within [`ATTEMPT`].
fn reaches(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, ATTEMPT).is_ok()
}

/// Expect no connection to `addr` to be made: refused, or never answered.
#[track_caller]
fn unreachable(addr: SocketAddr) {
    assert!(
        TcpStream::connect_timeout(&addr, ATTEMPT).is_err(),
        "a connection to {addr} is made"
    );
}

// --- The device, one test at a time -------------------------------------------------------------

/// Held by each test for as long as it runs: see the module's documentation.
static MACHINE: Mutex<()> = Mutex::new(());

/// The device, held by one test, and as it was when that test took it. Dropping it puts back what
/// was left: see [`clean`].
struct Machine {
    before: Snapshot,
    _held: MutexGuard<'static, ()>,
}

impl Machine {
    /// The device, once no other test holds it, or `None` when this test can't change it: see the
    /// module's documentation.
    fn take() -> Option<Self> {
        let held = MACHINE.lock().unwrap_or_else(PoisonError::into_inner);

        let missing = if !sudo_works() {
            Some("sudo without a password")
        } else if !resolved_running() {
            Some("systemd-resolved running")
        } else if !has_nft() {
            Some("nft installed")
        } else {
            None
        };
        if let Some(missing) = missing {
            assert!(
                !on_ci(),
                "CI's Linux runners need {missing}, which these tests need"
            );
            eprintln!("skipped: these tests change the device, and need {missing}");
            return None;
        }
        if is_set_up() {
            assert!(
                !on_ci(),
                "this device has something `noos dns setup` sets up already, which these tests \
                 would take away: they refuse to run on it"
            );
            eprintln!(
                "skipped: this device has something `noos dns setup` sets up already, which \
                 these tests would take away"
            );
            return None;
        }

        Some(Self {
            before: Snapshot::take(),
            _held: held,
        })
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        clean(&self.before);
    }
}

/// Whether anything `noos dns setup` sets up is there: the unit, the table, or a lookup rule for
/// `.noos` in systemd-resolved.
fn is_set_up() -> bool {
    unit_known()
        || has_table()
        || run("resolvectl", &["domain"])
            .1
            .split_whitespace()
            .any(|domain| domain == "~noos")
}

/// The kernel's settings the setup leaves as they were.
const SYSCTLS: [&str; 3] = [
    "/proc/sys/net/ipv4/conf/all/route_localnet",
    "/proc/sys/net/ipv4/conf/lo/route_localnet",
    "/proc/sys/net/ipv4/ip_forward",
];

/// The folders whose whole tree, with what each file says, the setup may change and the removal
/// puts back: systemd's settings, at rest and at runtime, where its units and systemd-resolved's
/// settings are.
const TREES: [&str; 5] = [
    "/etc/systemd",
    "/run/systemd/system",
    "/run/systemd/network",
    "/run/systemd/resolved.conf.d",
    "/etc/resolv.conf",
];

/// The folders whose names, one level down, the setup may add to and the removal puts back: where
/// a program, the unit's or another, or what the setup keeps, would go.
const FOLDERS: [&str; 13] = [
    "/etc",
    "/bin",
    "/sbin",
    "/var/lib",
    "/opt",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/usr/local/libexec",
    "/usr/local/lib",
    "/usr/libexec",
    "/usr/lib",
    "/usr/sbin",
    "/usr/bin",
];

/// What is at a path, as far as the tests can read it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Folder {
        mode: u32,
        uid: u32,
    },
    /// A file, with what it says when the tests can read it.
    File {
        mode: u32,
        uid: u32,
        text: Option<Vec<u8>>,
    },
    Link(PathBuf),
}

/// Everything at and under `path`, by path, without following links.
fn walk(path: &Path, into: &mut BTreeMap<PathBuf, Entry>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    let (mode, uid) = (meta.mode(), meta.uid());
    if meta.file_type().is_symlink() {
        into.insert(
            path.to_owned(),
            Entry::Link(std::fs::read_link(path).unwrap_or_default()),
        );
    } else if meta.is_dir() {
        into.insert(path.to_owned(), Entry::Folder { mode, uid });
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.filter_map(Result::ok) {
                walk(&entry.path(), into);
            }
        }
    } else {
        into.insert(
            path.to_owned(),
            Entry::File {
                mode,
                uid,
                text: std::fs::read(path).ok(),
            },
        );
    }
}

/// The names in `folder`.
fn names(folder: &str) -> BTreeSet<String> {
    std::fs::read_dir(folder).map_or_default(|entries| {
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    })
}

/// The names of the device's network links, as `ip -o link` shows them.
fn links() -> BTreeSet<String> {
    run("ip", &["-o", "link", "show"])
        .1
        .lines()
        .filter_map(|line| line.split(':').nth(1))
        .map(|name| name.trim().split('@').next().unwrap_or_default().to_owned())
        .collect()
}

/// What the tests check is kept, or put back, on the device.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    /// The whole nftables ruleset, as [`ruleset`] shows it.
    ruleset: String,
    /// Where systemd-resolved sends lookups, and for which domains, globally and for each link:
    /// `resolvectl dns` and `resolvectl domain`.
    resolved: (String, String),
    /// The names of the network links.
    links: BTreeSet<String>,
    /// [`TREES`], by path.
    files: BTreeMap<PathBuf, Entry>,
    /// The names in each of [`FOLDERS`].
    folders: BTreeMap<String, BTreeSet<String>>,
    /// [`SYSCTLS`], by path.
    sysctls: BTreeMap<String, String>,
    /// What systemd says of the unit: its `LoadState`.
    unit: String,
    /// The addresses `localhost`, a name that doesn't end in `.noos`, has, as `getent ahosts`
    /// shows them.
    localhost: String,
}

impl Snapshot {
    fn take() -> Self {
        let mut files = BTreeMap::new();
        for tree in TREES {
            walk(Path::new(tree), &mut files);
        }
        Self {
            ruleset: ruleset(),
            resolved: (
                run("resolvectl", &["dns"]).1,
                run("resolvectl", &["domain"]).1,
            ),
            links: links(),
            files,
            folders: FOLDERS
                .into_iter()
                .map(|folder| (folder.to_owned(), names(folder)))
                .collect(),
            sysctls: SYSCTLS
                .into_iter()
                .map(|path| {
                    (
                        path.to_owned(),
                        std::fs::read_to_string(path).unwrap_or_default(),
                    )
                })
                .collect(),
            unit: unit_property("LoadState"),
            localhost: run("getent", &["ahosts", "localhost"]).1,
        }
    }

    /// Whether `path` was there, as far as this snapshot tells: in one of [`TREES`], or by its
    /// name in one of [`FOLDERS`]. Anywhere else, it wasn't.
    fn had(&self, path: &Path) -> bool {
        if self.files.contains_key(path) {
            return true;
        }
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        self.folders
            .get(&*folder.to_string_lossy())
            .is_some_and(|names| names.contains(&*name.to_string_lossy()))
    }

    /// Expect `self`, taken after `noos dns setup`, to have kept everything `before` had: every
    /// nftables table but `ip noos`, which the setup added, as it was, the kernel's settings, and
    /// how `localhost` resolves; and to have the unit, enabled.
    #[track_caller]
    fn kept(&self, before: &Snapshot) {
        let mut now = tables(&self.ruleset);
        assert!(
            now.remove(TABLE).is_some(),
            "the setup added the nftables table `ip noos`"
        );
        assert_eq!(
            now,
            tables(&before.ruleset),
            "every other nftables table is as it was"
        );
        assert_eq!(
            self.sysctls, before.sysctls,
            "the kernel's settings are as they were"
        );
        assert_eq!(
            self.localhost, before.localhost,
            "`localhost` resolves as before"
        );
        assert_eq!(self.unit, "loaded", "systemd has the unit {UNIT}");
        assert_eq!(
            unit_enabled(),
            (true, "enabled\n".to_owned()),
            "`systemctl is-enabled {UNIT}`"
        );
    }
}

/// Take away what the test made that is left on the device, and nothing `before` had: the setup's
/// own undo first, as root, when the test left anything of it; then by hand, what is left after
/// it, as after a failed test: the unit, nftables tables named for noos, files and folders named
/// for noos and links named for noos that `before` didn't have, files `before` had put back as
/// they were, and the kernel's settings; then systemd-resolved, restarted when where it sends
/// lookups isn't as it was.
fn clean(before: &Snapshot) {
    if unit_known() || has_table() {
        sudo(&[env!("CARGO_BIN_EXE_noos"), "dns", "remove", "--apply"]);
    }
    if before.unit == "not-found" && unit_known() {
        let fragment = unit_property("FragmentPath");
        sudo(&["systemctl", "disable", "--now", UNIT]);
        if !fragment.is_empty() {
            sudo(&["rm", "-f", &fragment]);
        }
        sudo(&["systemctl", "daemon-reload"]);
        sudo(&["systemctl", "reset-failed", UNIT]);
    }
    let had = tables(&before.ruleset);
    for head in tables(&ruleset()).into_keys() {
        if !had.contains_key(&head) && head.contains("noos") {
            let args: Vec<&str> = head.split_whitespace().collect();
            let mut command = vec!["nft", "delete"];
            command.extend(args);
            sudo(&command);
        }
    }
    let now = Snapshot::take();
    for path in now.files.keys() {
        if !before.files.contains_key(path) && path.to_string_lossy().contains("noos") {
            sudo(&["rm", "-rf", &path.to_string_lossy()]);
        }
    }
    for (path, entry) in &before.files {
        if let Entry::File {
            mode,
            text: Some(text),
            ..
        } = entry
            && now.files.get(path) != Some(entry)
        {
            let copy = tempfile::NamedTempFile::new().expect("a file to put back");
            std::fs::write(copy.path(), text).expect("write what the file said");
            let path = path.to_string_lossy();
            sudo(&["cp", &copy.path().to_string_lossy(), &path]);
            sudo(&["chmod", &format!("{:o}", mode & 0o7777), &path]);
        }
    }
    for (folder, names) in &now.folders {
        for name in names {
            if name.contains("noos") && !before.folders[folder].contains(name) {
                sudo(&["rm", "-rf", &format!("{folder}/{name}")]);
            }
        }
    }
    for link in &now.links {
        if link.contains("noos") && !before.links.contains(link) {
            sudo(&["ip", "link", "delete", link]);
        }
    }
    for (path, value) in &before.sysctls {
        if now.sysctls.get(path) != Some(value) {
            sudo(&["sh", "-c", "printf '%s' \"$1\" > \"$2\"", "sh", value, path]);
        }
    }
    if Snapshot::take().resolved != before.resolved || now.files != before.files {
        restart_resolved();
    }
}

// --- Nodes and servers ------------------------------------------------------------------------

/// A port nothing listens on on `127.0.0.1`, over TCP and UDP, from 20000-31999, out of the range
/// the system gives port-0 sockets. Each call takes the next one.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    const FIRST: u16 = 20_000;
    const COUNT: u16 = 12_000;

    let start = u16::try_from(std::process::id() & u32::from(u16::MAX)).expect("16 bits") % COUNT;
    loop {
        let port = FIRST + (start + NEXT.fetch_add(1, Ordering::SeqCst) % COUNT) % COUNT;
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
            && UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
        {
            return port;
        }
    }
}

/// A port below 1024, which a program that isn't root can't listen on, that nothing listens on on
/// `127.0.0.1`: a connection to it is refused.
fn free_low_port() -> u16 {
    (1..1024)
        .find(|port| {
            TcpStream::connect_timeout(&at(Ipv4Addr::LOCALHOST, *port), ATTEMPT)
                .is_err_and(|err| err.kind() == std::io::ErrorKind::ConnectionRefused)
        })
        .expect("a port below 1024 that nothing listens on")
}

/// A node, the `noos` binary's, in a data directory of its own and local network mode. Dropping
/// it stops it.
struct Node {
    home: TempDir,
    envs: Vec<(String, String)>,
    /// The noos binary its commands run: the build's, unless a test gives it another.
    exe: PathBuf,
    /// The umask its commands, and the node they start, run with, and `sudo` passes on.
    umask: Option<u32>,
}

impl Node {
    /// A node, not started, answering DNS queries on `127.0.0.1` at a port of its own.
    fn new() -> Self {
        let mut node = Self {
            home: tempfile::tempdir().expect("a NOOS_HOME"),
            envs: Vec::new(),
            exe: PathBuf::from(env!("CARGO_BIN_EXE_noos")),
            umask: None,
        };
        node.answer_on(free_port());
        node
    }

    /// Have the node answer DNS queries on `127.0.0.1:<port>` from when it next starts.
    fn answer_on(&mut self, port: u16) {
        self.env("NOOS_DNS_ADDRESS", &format!("127.0.0.1:{port}"));
    }

    /// Set a variable for every command, and for the node they start.
    fn env(&mut self, key: &str, value: &str) {
        self.envs.retain(|(set, _)| set != key);
        self.envs.push((key.to_owned(), value.to_owned()));
    }

    /// The address it answers DNS queries on, as `noos dns` shows it.
    fn server(&self) -> String {
        self.envs
            .iter()
            .find(|(key, _)| key == "NOOS_DNS_ADDRESS")
            .map(|(_, value)| value.clone())
            .expect("a NOOS_DNS_ADDRESS")
    }

    /// The port it answers DNS queries on.
    fn dns_port(&self) -> u16 {
        self.server()
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse().ok())
            .expect("a port")
    }

    /// `noos <args>` for this node.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = match self.umask {
            None => Command::new(&self.exe),
            Some(umask) => {
                let mut command = Command::new("/bin/sh");
                command
                    .arg("-c")
                    .arg(format!("umask {umask:03o} && exec \"$0\" \"$@\""))
                    .arg(&self.exe);
                command
            }
        };
        command
            .args(args)
            .env("NOOS_HOME", self.noos_home())
            .env("NOOS_NETWORK", "local")
            .env_remove("NOOS_DNS_ADDRESS")
            .env_remove("NOOS_TEST_DNS_ADDRESSES")
            .env_remove("NOOS_TEST_DNS_SETUP_SYSTEM")
            .env_remove("NOOS_TEST_DNS_SETUP_FAIL")
            .stdin(Stdio::null());
        for (key, value) in &self.envs {
            command.env(key, value);
        }
        command
    }

    /// Its `NOOS_HOME`, which nothing creates until a node starts.
    fn noos_home(&self) -> PathBuf {
        self.envs
            .iter()
            .find(|(key, _)| key == "NOOS_HOME")
            .map_or_else(
                || self.home.path().join("noos"),
                |(_, value)| PathBuf::from(value),
            )
    }

    fn output(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run the noos binary")
    }

    /// Run `noos <args>` and expect it to exit 0 and say nothing on stderr. Returns its stdout.
    #[track_caller]
    fn stdout_of(&self, args: &[&str]) -> String {
        let output = self.output(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "`noos {}` failed: {stderr}",
            args.join(" ")
        );
        assert_eq!(stderr, "", "`noos {}` said something", args.join(" "));
        String::from_utf8(output.stdout).expect("UTF-8 output")
    }

    /// Run `noos <args>` and expect it to exit 0 and print nothing anywhere.
    #[track_caller]
    fn quiet(&self, args: &[&str]) {
        assert_eq!(
            self.stdout_of(args),
            "",
            "`noos {}` printed",
            args.join(" ")
        );
    }

    /// Run `noos <args>` and expect it to exit 1, print nothing, and say exactly `stderr`.
    #[track_caller]
    fn fails(&self, args: &[&str], stderr: &str) {
        let output = self.output(args);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            stderr,
            "`noos {}` said",
            args.join(" ")
        );
        assert_eq!(
            output.status.code(),
            Some(1),
            "`noos {}` exit code",
            args.join(" ")
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "",
            "`noos {}` printed",
            args.join(" ")
        );
    }

    /// What `noos dns` prints.
    fn dns(&self) -> String {
        self.stdout_of(&["dns"])
    }

    /// Wait up to 10 seconds for `noos dns` to print `expected`.
    #[track_caller]
    fn until_dns(&self, expected: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            let shown = self.dns();
            if shown == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "`noos dns` printed:\n{shown}\nexpected:\n{expected}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Wait up to 10 seconds for the first line of `noos dns` to be `expected`.
    #[track_caller]
    fn until_dns_first_line(&self, expected: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            let shown = self.dns();
            if shown.lines().next() == Some(expected) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "`noos dns` printed:\n{shown}\nexpected it to start with {expected:?}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Have `member` join this node's network.
    fn invite(&self, member: &Node) {
        let code = self.stdout_of(&["invite"]);
        member.quiet(&["join", code.trim()]);
    }

    /// `noos dns setup`, which works and prints nothing.
    #[track_caller]
    fn setup(&self) {
        self.quiet(&["dns", "setup"]);
    }

    /// Stop the node, if one runs.
    fn stop(&self) {
        let _ = self.output(&["stop"]);
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `noos dns`'s output while on and answering on `server`, with one line per `(name, address,
/// port, listening)`, in the order given and padded as `noos dns` pads them.
fn listing(server: &str, lines: &[(&str, Ipv4Addr, u16, bool)]) -> String {
    use std::fmt::Write as _;
    let width = lines.iter().map(|(name, ..)| name.len()).max().unwrap_or(0) + 2;
    let addresses: Vec<String> = lines
        .iter()
        .map(|(_, address, port, _)| format!("{address}:{port}"))
        .collect();
    let address_width = addresses.iter().map(String::len).max().unwrap_or(0) + 2;
    let mut text = format!("on, answering on {server}\n");
    for ((name, _, _, listening), address) in lines.iter().zip(&addresses) {
        let state = if *listening {
            "listening"
        } else {
            "not listening"
        };
        let _ = writeln!(text, "{name:width$}{address:address_width$}{state}");
    }
    text
}

/// This node, which the tests set up, in a network named `reno` with a member. Its fields go in
/// the order they stop.
struct Network {
    this: Node,
    member: Node,
}

impl Network {
    fn start() -> Self {
        Self::start_with(|_| ())
    }

    /// The network, with `change` made to this node before it starts.
    fn start_with(change: impl FnOnce(&mut Node)) -> Self {
        let mut this = Node::new();
        change(&mut this);
        let member = Node::new();
        this.invite(&member);
        this.quiet(&["net", "name", "reno"]);
        Self { this, member }
    }
}

/// A server on `127.0.0.1` at a port of its own, that answers each connection as `answer` does.
/// Dropping it stops it.
struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn serve_on(port: u16, answer: fn(TcpStream, &'static str), label: &'static str) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .unwrap_or_else(|err| panic!("bind 127.0.0.1:{port}: {err}"));
        listener
            .set_nonblocking(true)
            .expect("a listener that can be stopped");
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        thread::spawn(move || answer(stream, label));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            thread: Some(thread),
        }
    }

    /// `tcp:127.0.0.1:<port>`, the address its name is exposed at.
    fn tcp(&self) -> String {
        format!("tcp:127.0.0.1:{}", self.port)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// HTTP servers that answer every request with their label.
struct Http;

impl Http {
    fn serve(label: &'static str) -> Server {
        Self::serve_on(free_port(), label)
    }

    /// The same, at `port`, which nothing else may listen on.
    fn serve_on(port: u16, label: &'static str) -> Server {
        Server::serve_on(port, answer_http, label)
    }
}

/// Read a request's head from `stream`, and answer it with `label`.
fn answer_http(mut stream: TcpStream, label: &str) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(WAIT));
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{label}",
        label.len()
    );
}

/// Greet a connection as an SSH server does, as the software `label`, read the client's greeting,
/// and close it.
fn answer_ssh(mut stream: TcpStream, label: &str) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(WAIT));
    let _ = writeln!(stream, "SSH-2.0-{label}\r");
    let mut line = Vec::new();
    let mut byte = [0];
    while !line.ends_with(b"\n") {
        match stream.read(&mut byte) {
            Ok(1) => line.push(byte[0]),
            _ => return,
        }
    }
}

/// A `sudo` first on `PATH` that records each run and refuses, as `sudo` does when the password is
/// wrong, or when it is cancelled, saying on stderr what `sudo` says then.
struct SudoStub {
    dir: TempDir,
}

/// How a [`SudoStub`] refuses.
#[derive(Debug, Clone, Copy)]
enum Refusal {
    /// It exits 1, as after three wrong passwords.
    WrongPassword,
    /// It is ended by SIGINT, as by Ctrl+C at its prompt.
    Cancelled,
    /// It waits at its prompt until it is interrupted, and then exits 1, as `sudo` does when
    /// Ctrl+C interrupts the terminal's foreground group.
    AtThePrompt,
}

impl SudoStub {
    fn new(refusal: Refusal) -> Self {
        let dir = tempfile::tempdir().expect("a folder for the sudo stub");
        let refuse = match refusal {
            Refusal::WrongPassword => "exit 1",
            Refusal::Cancelled => "kill -INT $$",
            Refusal::AtThePrompt => "trap 'exit 1' INT\nwhile :; do sleep 0.1; done",
        };
        let script = dir.path().join("sudo");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\necho 'Sorry, try again.' >&2\necho 'sudo: 3 incorrect password attempts' >&2\n{refuse}\n",
                dir.path().join("runs").display()
            ),
        )
        .expect("write the sudo stub");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("make the sudo stub runnable");
        Self { dir }
    }

    /// Give `node`'s commands a `PATH` with this stub first.
    fn put_on(&self, node: &mut Node) {
        let path = std::env::join_paths(std::iter::once(self.dir.path().to_path_buf()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .expect("a PATH");
        node.env("PATH", &path.to_string_lossy());
    }

    /// Whether anything ran it.
    fn ran(&self) -> bool {
        self.dir.path().join("runs").exists()
    }
}

/// `address` at `port`.
fn at(address: Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr::from((address, port))
}

/// Ports to try besides a service's own: the one `curl` uses with none, and others from all over,
/// below 1024 and above.
fn other_ports() -> Vec<u16> {
    vec![80, 1, 22, 443, 8080, 40_000, 65535, free_port()]
}

// --- The tests --------------------------------------------------------------------------------

/// After `noos dns setup`, which prints nothing, a service exposed on this node is reached by
/// name with `curl`, at no port, at its own port, and at any other port; systemd-resolved gives
/// its name the address `noos dns` lists for it, and so does the system's resolver every program
/// asks; and `noos dns` is on, the service listening at that address.
#[test]
fn setup_reaches_a_service_on_this_node_by_name_at_any_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let server = Http::serve("next on this node");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    until_looked_up("next.reno.noos", FIRST);
    assert_eq!(getent("next.reno.noos"), [FIRST.to_string()]);
    until_curl("http://next.reno.noos/", "next on this node");
    until_curl(
        &format!("http://next.reno.noos:{}/", server.port),
        "next on this node",
    );
    for port in other_ports() {
        until_curl(
            &format!("http://next.reno.noos:{port}/"),
            "next on this node",
        );
    }
}

/// The same for a service exposed on a member.
#[test]
fn setup_reaches_a_service_on_a_member_by_name_at_any_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let web = Http::serve("web on a member");
    net.member.quiet(&["expose", "web", &web.tcp()]);

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("web", FIRST, web.port, true)],
    ));
    until_looked_up("web.reno.noos", FIRST);
    until_curl("http://web.reno.noos/", "web on a member");
    until_curl(
        &format!("http://web.reno.noos:{}/", web.port),
        "web on a member",
    );
    for port in other_ports() {
        until_curl(&format!("http://web.reno.noos:{port}/"), "web on a member");
    }
}

/// With a service `next` exposed at `tcp:127.0.0.1:3000` on a member, after `noos dns setup`,
/// `curl` reaches it at `http://next.reno.noos/`, at `http://next.reno.noos:3000/` and at any
/// other port; `resolvectl query next.reno.noos` shows the address `noos dns` lists for `next`,
/// and still does after `systemctl restart systemd-resolved`.
#[test]
fn setup_reaches_next_exposed_at_3000_by_name_and_resolvectl_shows_it() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let server = Http::serve_on(3000, "next at 3000");
    net.member.quiet(&["expose", "next", "tcp:127.0.0.1:3000"]);

    net.this.setup();

    net.this
        .until_dns(&listing(&net.this.server(), &[("next", FIRST, 3000, true)]));
    until_resolvectl_shows("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "next at 3000");
    until_curl("http://next.reno.noos:3000/", "next at 3000");
    for port in other_ports() {
        until_curl(&format!("http://next.reno.noos:{port}/"), "next at 3000");
    }

    assert!(restart_resolved(), "restart systemd-resolved");
    until_resolvectl_shows("next.reno.noos", FIRST);
    until_looked_up("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "next at 3000");
    drop(server);
}

/// `ssh ssh.reno.noos` reaches the SSH server the service `ssh` is exposed at: `ssh` connects to
/// the service's address at port 22, and gets that server's greeting.
#[test]
fn ssh_reaches_the_ssh_server_of_a_service_by_name() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let sshd = Server::serve_on(free_port(), answer_ssh, "noos_test_sshd");
    net.member.quiet(&["expose", "ssh", &sshd.tcp()]);

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("ssh", FIRST, sshd.port, true)],
    ));
    let deadline = Instant::now() + WAIT;
    loop {
        let output = Command::new("ssh")
            .args([
                "-v",
                "-F",
                "/dev/null",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
                "-o",
                "GlobalKnownHostsFile=/dev/null",
                "-o",
                "ConnectTimeout=2",
                "ssh.reno.noos",
                "true",
            ])
            .stdin(Stdio::null())
            .output()
            .expect("run ssh");
        let said = String::from_utf8_lossy(&output.stderr);
        if said.contains(&format!("Connecting to ssh.reno.noos [{FIRST}] port 22."))
            && said.contains("remote software version noos_test_sshd")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "`ssh ssh.reno.noos` didn't reach the server at {FIRST} port 22:\n{said}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// A service exposed at a port below 1024, which a node that isn't root can't listen on, shows
/// `listening` after `noos dns setup`, as a connection to that port of its address reaches the
/// node: here nothing serves the service, so the node closes it without any bytes, at that port
/// and at any other.
#[test]
fn a_service_at_a_port_below_1024_is_listening_after_setup() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let low = free_low_port();
    net.this
        .quiet(&["expose", "low", &format!("tcp:127.0.0.1:{low}")]);

    net.this.setup();

    net.this
        .until_dns(&listing(&net.this.server(), &[("low", FIRST, low, true)]));
    for port in [low].into_iter().chain(other_ports()) {
        closed_without_any_bytes(at(FIRST, port));
    }
}

/// Each service's address goes to that service, at any port, whichever node exposes it.
#[test]
fn each_address_goes_to_its_own_service_at_any_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let (a, b) = (Http::serve("a on this node"), Http::serve("b on a member"));
    // This node learns `a` as it exposes it, and `b` only after `a` has the first address: a
    // node gives the names it learns in one round addresses in an order of its own.
    net.this.quiet(&["expose", "a", &a.tcp()]);
    net.this.quiet(&["dns", "on"]);
    net.this
        .until_dns(&listing(&net.this.server(), &[("a", FIRST, a.port, true)]));
    net.member.quiet(&["expose", "b", &b.tcp()]);
    net.this.setup();
    let second = Ipv4Addr::new(127, 77, 0, 2);
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("a", FIRST, a.port, true), ("b", second, b.port, true)],
    ));

    for port in [a.port, b.port].into_iter().chain(other_ports()) {
        until_answered(at(FIRST, port), "a on this node");
        until_answered(at(second, port), "b on a member");
    }
}

/// On Linux, the names above `127.77.0.254`, up to the last address of the `noos dns` range, are
/// reached at any port too: here at `127.77.0.255` and `127.77.255.254`.
#[test]
fn addresses_above_127_77_0_254_are_reached_at_any_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let (last, above) = (
        Ipv4Addr::new(127, 77, 0, 254),
        Ipv4Addr::new(127, 77, 0, 255),
    );
    let net = Network::start_with(|node| node.env("NOOS_TEST_DNS_ADDRESSES", "127.77.0.254"));
    let (at_last, at_above) = (Http::serve("at .254"), Http::serve("at .255"));
    net.this.quiet(&["expose", "last", &at_last.tcp()]);
    net.this.quiet(&["dns", "on"]);
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("last", last, at_last.port, true)],
    ));
    net.this.quiet(&["expose", "above", &at_above.tcp()]);

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[
            ("above", above, at_above.port, true),
            ("last", last, at_last.port, true),
        ],
    ));
    until_looked_up("above.reno.noos", above);
    until_curl("http://above.reno.noos/", "at .255");
    for port in [at_last.port, at_above.port]
        .into_iter()
        .chain(other_ports())
    {
        until_answered(at(last, port), "at .254");
        until_answered(at(above, port), "at .255");
    }
    drop(net);

    let end = Ipv4Addr::new(127, 77, 255, 254);
    let net = Network::start_with(|node| node.env("NOOS_TEST_DNS_ADDRESSES", "127.77.255.254"));
    let at_end = Http::serve("at the end");
    net.this.quiet(&["expose", "end", &at_end.tcp()]);
    net.this.setup();
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("end", end, at_end.port, true)],
    ));
    until_curl("http://end.reno.noos/", "at the end");
    for port in [at_end.port].into_iter().chain(other_ports()) {
        until_answered(at(end, port), "at the end");
    }
}

/// A connection to any port of a service's address goes to the service as a connection to its own
/// port does: when no node accepts it, as nothing listens where the service is exposed, it is
/// closed without any bytes. One to an address no name has reaches nothing: no program listens
/// there.
#[test]
fn a_connection_no_node_accepts_is_closed_without_any_bytes_at_any_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let port = free_port();
    net.this
        .quiet(&["expose", "down", &format!("tcp:127.0.0.1:{port}")]);
    net.this.setup();
    net.this
        .until_dns(&listing(&net.this.server(), &[("down", FIRST, port, true)]));

    for other in [port].into_iter().chain(other_ports()) {
        closed_without_any_bytes(at(FIRST, other));
        unreachable(at(Ipv4Addr::new(127, 77, 0, 200), other));
        unreachable(at(Ipv4Addr::new(127, 77, 3, 7), other));
    }
}

/// What `noos dns setup` sets up is kept by the system, not by the node: systemd has the unit
/// `noos-dns.service`, enabled, which runs a program only root can change; lookups of `.noos`
/// names go to the node after systemd-resolved restarts; and when the ports' rules are gone, as
/// at boot, the unit sets them up again, with the noos the user ran gone.
#[test]
fn setup_is_kept_by_the_system() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    // This node's commands, and the node itself, run a copy of noos, which goes away after the
    // setup, as when the CLI is moved or uninstalled: what runs at boot is the system's.
    let copy = tempfile::tempdir().expect("a folder for a copy of noos");
    let exe = copy.path().join("noos");
    std::fs::copy(env!("CARGO_BIN_EXE_noos"), &exe).expect("copy noos");
    let mut net = Network::start_with(|node| node.exe = exe.clone());
    let kept = Http::serve("kept by the system");
    net.this.quiet(&["expose", "kept", &kept.tcp()]);

    net.this.setup();

    std::fs::remove_file(&exe).expect("remove the copy of noos");
    net.this.exe = PathBuf::from(env!("CARGO_BIN_EXE_noos"));
    assert_eq!(
        unit_enabled(),
        (true, "enabled\n".to_owned()),
        "`systemctl is-enabled {UNIT}`"
    );
    let program = unit_program().expect("the unit runs a program");
    let meta = std::fs::metadata(&program)
        .unwrap_or_else(|err| panic!("{} is there: {err}", program.display()));
    assert_eq!(meta.uid(), 0, "{} is root's", program.display());
    assert_eq!(
        meta.permissions().mode() & 0o022,
        0,
        "only root can write to {}",
        program.display()
    );

    // As at boot: systemd-resolved starts afresh, and the ports' rules aren't there until the
    // unit runs.
    assert!(restart_resolved(), "restart systemd-resolved");
    until_looked_up("kept.reno.noos", FIRST);
    let gone = free_port();
    sudo(&["systemctl", "stop", UNIT]);
    sudo(&["nft", "delete", "table", "ip", "noos"]);
    assert!(!has_table(), "the test took the ports' rules away");
    unreachable(at(FIRST, gone));
    assert!(sudo(&["systemctl", "start", UNIT]).0, "the unit runs");

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("kept", FIRST, kept.port, true)],
    ));
    until_looked_up("kept.reno.noos", FIRST);
    for port in [kept.port, gone].into_iter().chain(other_ports()) {
        until_curl(
            &format!("http://kept.reno.noos:{port}/"),
            "kept by the system",
        );
    }
}

/// A table of another program's, with a rule that sends a port of `127.78.0.1` to a server, as
/// Docker's send ports to its containers. Dropping it takes it away.
struct TheirTable {
    name: String,
}

impl TheirTable {
    fn load(port: u16) -> Self {
        let name = format!("theirs_{}", std::process::id());
        let rules = format!(
            "table ip {name} {{\n\tchain output {{\n\t\ttype nat hook output priority -100;\n\t\t\
             ip daddr 127.78.0.1 tcp dport 9 dnat to 127.0.0.1:{port}\n\t}}\n}}\n"
        );
        let mut nft = Command::new("sudo")
            .args(["-n", "nft", "-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("run nft");
        nft.stdin
            .take()
            .expect("a piped stdin")
            .write_all(rules.as_bytes())
            .expect("send nft the rules");
        assert!(
            nft.wait().expect("wait for nft").success(),
            "load their table"
        );
        Self { name }
    }
}

impl Drop for TheirTable {
    fn drop(&mut self) {
        sudo(&["nft", "delete", "table", "ip", &self.name]);
    }
}

/// Firewall rules that were on the device before stay as they were, and keep working; so do the
/// kernel's settings, names that don't end in `.noos`, and other connections to loopback
/// addresses: to `127.0.0.1` at a service's own port and at others, and to `127.0.0.2`.
#[test]
fn setup_leaves_the_firewall_and_other_loopback_connections_alone() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let theirs_server = Http::serve("their rule's server");
    let theirs = TheirTable::load(theirs_server.port);
    let before = Snapshot::take();
    until_answered(at(Ipv4Addr::new(127, 78, 0, 1), 9), "their rule's server");
    let net = Network::start();
    let server = Http::serve("the server itself");
    net.this.quiet(&["expose", "alone", &server.tcp()]);
    let other = Http::serve("another server");

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("alone", FIRST, server.port, true)],
    ));
    until_curl("http://alone.reno.noos/", "the server itself");
    Snapshot::take().kept(&before);
    assert!(
        tables(&ruleset()).contains_key(&format!("table ip {}", theirs.name)),
        "their table is there"
    );
    until_answered(at(Ipv4Addr::new(127, 78, 0, 1), 9), "their rule's server");

    assert_eq!(
        get(at(Ipv4Addr::LOCALHOST, server.port)).as_deref(),
        Ok("the server itself")
    );
    assert_eq!(
        get(at(Ipv4Addr::LOCALHOST, other.port)).as_deref(),
        Ok("another server")
    );
    // The test's own listeners, on `127.0.0.1` and on `127.0.0.2`, get the connections to them
    // themselves.
    for address in [Ipv4Addr::LOCALHOST, Ipv4Addr::new(127, 0, 0, 2)] {
        let listener = TcpListener::bind((address, 0)).expect("a listener");
        let addr = listener.local_addr().expect("its address");
        let _client = TcpStream::connect_timeout(&addr, WAIT).expect("connect to the listener");
        listener
            .accept()
            .expect("the listener takes the connection");
    }

    net.this.quiet(&["dns", "remove"]);
    until_answered(at(Ipv4Addr::new(127, 78, 0, 1), 9), "their rule's server");
    assert_eq!(Snapshot::take(), before, "the device is as it was");
}

/// A name that doesn't end in `.noos` resolves as before `noos dns setup`, for every program:
/// `localhost` and this device's own name to the same addresses, and a name on the internet, which
/// systemd-resolved sends to the device's own DNS servers, to an address still.
#[test]
fn names_not_ending_in_noos_resolve_as_before() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let host = run("hostname", &[]).1.trim().to_owned();
    let local: Vec<(String, Vec<String>)> = ["localhost", host.as_str()]
        .into_iter()
        .map(|name| (name.to_owned(), getent(name)))
        .filter(|(_, found)| !found.is_empty())
        .collect();
    let internet = !getent("github.com").is_empty();
    let net = Network::start();
    let server = Http::serve("next");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    until_curl("http://next.reno.noos/", "next");
    for (name, found) in &local {
        assert_eq!(&getent(name), found, "{name} resolves as before");
    }
    if internet {
        let deadline = Instant::now() + WAIT;
        while getent("github.com").is_empty() {
            assert!(Instant::now() < deadline, "github.com resolves as before");
            thread::sleep(Duration::from_millis(200));
        }
    } else {
        assert!(!on_ci(), "CI's runners resolve github.com");
    }
}

/// The address [`GlobalDns`] gives `ordinary.example`.
const ORDINARY: Ipv4Addr = Ipv4Addr::new(127, 78, 9, 9);

/// A DNS server in systemd-resolved's global settings, as a device's own DNS server may be, on
/// `127.0.0.1` at a port of its own, routing `.example` names: it gives `ordinary.example`
/// [`ORDINARY`], and answers every other name with NXDOMAIN, as the internet's DNS servers answer
/// a `.noos` name. Dropping it takes it away, and its settings with it.
struct GlobalDns {
    file: PathBuf,
    made_dir: bool,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl GlobalDns {
    fn start() -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, free_port())).expect("a DNS socket");
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("a DNS socket that can be stopped");
        let port = socket.local_addr().expect("its address").port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let mut query = [0; 1500];
            while !stopping.load(Ordering::SeqCst) {
                if let Ok((len, from)) = socket.recv_from(&mut query)
                    && let Some(answer) = global_answer(&query[..len])
                {
                    let _ = socket.send_to(&answer, from);
                }
            }
        });

        let dir = Path::new("/etc/systemd/resolved.conf.d");
        let made_dir = !dir.exists();
        assert!(sudo(&["mkdir", "-p", "/etc/systemd/resolved.conf.d"]).0);
        let file = dir.join("00-noos-test-global.conf");
        let text = tempfile::NamedTempFile::new().expect("a file for the settings");
        std::fs::write(
            text.path(),
            format!("[Resolve]\nDNS=127.0.0.1:{port}\nDomains=~example\n"),
        )
        .expect("write the settings");
        let path = file.to_string_lossy().into_owned();
        assert!(sudo(&["cp", &text.path().to_string_lossy(), &path]).0);
        assert!(sudo(&["chmod", "644", &path]).0);
        let global = Self {
            file,
            made_dir,
            stop,
            thread: Some(thread),
        };
        assert!(restart_resolved(), "restart systemd-resolved");
        until_looked_up("ordinary.example", ORDINARY);
        global
    }
}

impl Drop for GlobalDns {
    fn drop(&mut self) {
        sudo(&["rm", "-f", &self.file.to_string_lossy()]);
        if self.made_dir {
            sudo(&["rmdir", "/etc/systemd/resolved.conf.d"]);
        }
        restart_resolved();
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// [`GlobalDns`]'s answer to `query`, a DNS query of one question: its own address for an `A`
/// query of `ordinary.example`, no address for another type of it, and NXDOMAIN for any other
/// name. `None` for what isn't such a query.
fn global_answer(query: &[u8]) -> Option<Vec<u8>> {
    if query.len() < 12 || query[2] & 0x80 != 0 || query[4..6] != [0, 1] {
        return None;
    }
    let mut at = 12;
    let mut labels = Vec::new();
    loop {
        let len = usize::from(*query.get(at)?);
        at += 1;
        if len == 0 {
            break;
        }
        labels.push(String::from_utf8_lossy(query.get(at..at + len)?).to_ascii_lowercase());
        at += len;
    }
    let question = query.get(12..at + 4)?;
    let qtype = u16::from_be_bytes([query[at], query[at + 1]]);
    let known = labels == ["ordinary", "example"];
    let answers = u8::from(known && qtype == 1);
    let rcode = if known { 0 } else { 3 };
    let mut answer = vec![
        query[0],
        query[1],
        0x80 | (query[2] & 0x79),
        0x80 | rcode,
        0,
        1,
        0,
        answers,
        0,
        0,
        0,
        0,
    ];
    answer.extend_from_slice(question);
    if answers == 1 {
        answer.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 5, 0, 4]);
        answer.extend_from_slice(&ORDINARY.octets());
    }
    Some(answer)
}

/// With a DNS server in systemd-resolved's global settings that answers the names it doesn't know
/// with NXDOMAIN, as a device's own DNS servers answer a `.noos` name, `noos dns setup` sends every
/// lookup of a `.noos` name to the node all the same, and the other names still go where they went,
/// before and after systemd-resolved restarts.
#[test]
fn setup_sends_noos_names_to_the_node_past_a_global_dns_server() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let global = GlobalDns::start();
    let net = Network::start();
    let server = Http::serve("next");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    assert_eq!(
        looked_up("next.reno.noos"),
        Vec::<Ipv4Addr>::new(),
        "the global DNS server knows no .noos name"
    );

    net.this.setup();

    for restart in [false, true] {
        if restart {
            assert!(restart_resolved(), "restart systemd-resolved");
        }
        until_looked_up("next.reno.noos", FIRST);
        until_resolvectl_shows("next.reno.noos", FIRST);
        until_curl("http://next.reno.noos/", "next");
        until_looked_up("ordinary.example", ORDINARY);
    }
    drop(global);
}

/// Running `noos dns setup` again succeeds, and points lookups at the address the node answers on
/// now: here, after the node restarted on another DNS port, started by `noos dns setup` itself.
#[test]
fn setup_again_points_lookups_where_the_node_answers_now() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let mut net = Network::start();
    let first = Http::serve("before the restart");
    net.this.quiet(&["expose", "first", &first.tcp()]);
    net.this.setup();
    net.this.setup();
    until_looked_up("first.reno.noos", FIRST);
    until_curl("http://first.reno.noos/", "before the restart");

    net.this.stop();
    net.this.answer_on(free_port());
    net.this.setup();

    let second = Http::serve("after the restart");
    net.this.quiet(&["expose", "second", &second.tcp()]);
    let address = Ipv4Addr::new(127, 77, 0, 2);
    net.this.until_dns(&listing(
        &net.this.server(),
        &[
            ("first", FIRST, first.port, true),
            ("second", address, second.port, true),
        ],
    ));
    until_looked_up("second.reno.noos", address);
    until_looked_up("first.reno.noos", FIRST);
    until_curl("http://second.reno.noos/", "after the restart");
    Snapshot::take().kept(&machine.before);
}

/// While the node can't answer on its DNS address, as something else holds the port, `noos dns
/// setup` succeeds all the same and points lookups there, and they work once the node answers.
#[test]
fn setup_while_the_node_cannot_answer_points_lookups_there_all_the_same() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let held = net.this.dns_port();
    let busy = Http::serve("answered while held");
    net.this.quiet(&["expose", "held", &busy.tcp()]);
    // DNS is off, so the node doesn't listen there yet, and something else takes the port first.
    let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, held)).expect("hold the DNS port, TCP");
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, held)).expect("hold the DNS port, UDP");

    net.this.setup();

    net.this
        .until_dns_first_line(&format!("on, not answering on {}", net.this.server()));
    drop((tcp, udp));
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("held", FIRST, busy.port, true)],
    ));
    until_looked_up("held.reno.noos", FIRST);
    until_curl("http://held.reno.noos/", "answered while held");
}

/// Lookups go to the numeric address the node answers on, when its DNS address is `localhost`, and
/// `[::1]` where the device has IPv6.
#[test]
fn setup_points_lookups_at_the_numeric_address_of_the_host() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let mut net = Network::start_with(|node| {
        node.env("NOOS_DNS_ADDRESS", &format!("localhost:{}", free_port()));
    });
    let server = Http::serve("by number");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_looked_up("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "by number");

    if UdpSocket::bind("[::1]:0").is_err() {
        assert!(!on_ci(), "CI's runners have IPv6 on their loopback");
        return;
    }
    net.this.stop();
    net.this
        .env("NOOS_DNS_ADDRESS", &format!("[::1]:{}", free_port()));
    net.this.setup();
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    until_looked_up("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "by number");
}

/// With a restrictive umask, which `sudo` passes on to the machine work, `noos dns setup` still
/// lets the node take the connections to any port: `curl` reaches the service by name at any
/// port.
#[test]
fn setup_with_a_restrictive_umask_reaches_a_service_at_any_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start_with(|node| node.umask = Some(0o077));
    let server = Http::serve("private by default");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    for port in [server.port].into_iter().chain(other_ports()) {
        until_curl(
            &format!("http://next.reno.noos:{port}/"),
            "private by default",
        );
    }
}

/// A listener that keeps every byte it is sent, on `addr`, until dropped.
struct Sink {
    port: u16,
    got: Arc<Mutex<Vec<u8>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Sink {
    /// A sink on `ip`, at the first port from `from` to 40999, the last the setup picks from, that
    /// no other program listens on: a port the test holds, wherever the device's other programs,
    /// and its connections' own ports, are.
    fn first_free(ip: Ipv4Addr, from: u16) -> Self {
        (from..=40_999)
            .find_map(|port| Self::on(at(ip, port)).ok())
            .unwrap_or_else(|| panic!("a port on {ip} from {from} to 40999 that is free"))
    }

    fn on(addr: SocketAddr) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        listener
            .set_nonblocking(true)
            .expect("a listener that can be stopped");
        let (got, stop) = (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(AtomicBool::new(false)),
        );
        let (keeping, stopping) = (Arc::clone(&got), Arc::clone(&stop));
        let thread = thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let keeping = Arc::clone(&keeping);
                        thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(WAIT));
                            let mut bytes = Vec::new();
                            let _ = stream.read_to_end(&mut bytes);
                            keeping
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .extend(bytes);
                        });
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        Ok(Self {
            port: addr.port(),
            got,
            stop,
            thread: Some(thread),
        })
    }

    /// Every byte it was sent.
    fn got(&self) -> Vec<u8> {
        self.got
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// While another program listens on every address at the first port the setup would send the
/// connections to, from 40000, the setup sends them to another port: they reach the service, at
/// any port, and that program is sent nothing.
#[test]
fn setup_sends_the_ports_where_no_other_program_listens() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let theirs = Sink::first_free(Ipv4Addr::UNSPECIFIED, 40_000);
    let net = Network::start();
    let server = Http::serve("not theirs");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    for port in [server.port].into_iter().chain(other_ports()) {
        until_curl(&format!("http://next.reno.noos:{port}/"), "not theirs");
    }
    assert_eq!(theirs.got(), b"", "the other program was sent nothing");
}

/// Other programs' listeners on `127.0.0.1` at the ports the setup picks from get none of the
/// connections to a service's address, before and after the node restarts.
#[test]
fn listeners_of_other_programs_on_localhost_get_none_of_the_connections() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let mut others = vec![Sink::first_free(Ipv4Addr::LOCALHOST, 40_000)];
    others.push(Sink::first_free(Ipv4Addr::LOCALHOST, others[0].port + 1));
    others.push(Sink::first_free(
        Ipv4Addr::LOCALHOST,
        40_254.max(others[1].port + 1),
    ));
    let net = Network::start();
    let server = Http::serve("not theirs");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();

    for restart in [false, true] {
        if restart {
            net.this.stop();
            net.this.dns();
        }
        net.this.until_dns(&listing(
            &net.this.server(),
            &[("next", FIRST, server.port, true)],
        ));
        for port in [server.port].into_iter().chain(other_ports()) {
            until_curl(&format!("http://next.reno.noos:{port}/"), "not theirs");
        }
    }
    for other in &others {
        assert_eq!(other.got(), b"", "a listener on 127.0.0.1 was sent nothing");
    }
}

/// `noos dns remove` prints nothing, undoes everything `noos dns setup` did, and turns `noos dns`
/// off: the device is as it was, the unit and the program it ran are gone, systemd-resolved no
/// longer has the names, and each port of the service's address reaches what it reached before the
/// setup: nothing, unless another program listens on every address at that port, as an sshd at
/// port 22 does.
#[test]
fn remove_undoes_everything_setup_did() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let gone = Http::serve("before the remove");
    net.this.quiet(&["expose", "gone", &gone.tcp()]);
    let ports: Vec<u16> = [gone.port].into_iter().chain(other_ports()).collect();
    let reached: Vec<bool> = ports.iter().map(|port| reaches(at(FIRST, *port))).collect();
    assert!(
        !reached[0],
        "nothing reaches the service's own port before the setup"
    );
    net.this.setup();
    until_curl("http://gone.reno.noos/", "before the remove");
    let program = unit_program().expect("the unit runs a program");

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(net.this.dns(), "off\n");
    assert!(!has_table(), "the nftables table `ip noos` is gone");
    assert_eq!(
        unit_property("LoadState"),
        "not-found",
        "systemd has no {UNIT}"
    );
    assert!(!unit_enabled().0, "`systemctl is-enabled {UNIT}` fails");
    assert_eq!(
        program.exists(),
        machine.before.had(&program),
        "{} is there only if it was before the setup",
        program.display()
    );
    assert_eq!(
        looked_up("gone.reno.noos"),
        Vec::<Ipv4Addr>::new(),
        "nothing resolves the name"
    );
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
    for (port, reached) in ports.into_iter().zip(reached) {
        if reached {
            assert!(
                reaches(at(FIRST, port)),
                "a connection to {FIRST}:{port} is made, as before the setup"
            );
        } else {
            unreachable(at(FIRST, port));
        }
    }
}

/// A folder `/var/lib/noos` that was there before the setup, of root's but another program's,
/// keeps its permissions through the setup, and stays after the removal, with the setup's files
/// gone from it.
#[test]
fn a_state_folder_that_was_there_stays_as_it_was() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let folder = Path::new("/var/lib/noos");
    assert!(sudo(&["mkdir", "-m", "711", "/var/lib/noos"]).0);
    let net = Network::start();
    let server = Http::serve("next");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    until_curl("http://next.reno.noos:1/", "next");
    let mode = |path: &Path| {
        std::fs::metadata(path)
            .map(|meta| meta.mode() & 0o7777)
            .ok()
    };
    assert_eq!(
        mode(folder),
        Some(0o711),
        "its permissions are as they were"
    );

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(mode(folder), Some(0o711), "it is there, as it was");
    assert_eq!(
        sudo(&["ls", "-A", "/var/lib/noos"]),
        (true, String::new()),
        "the setup's files are gone from it"
    );
    sudo(&["rmdir", "/var/lib/noos"]);
}

/// On a device that isn't set up, `noos dns remove` does nothing at all: it asks for no rights,
/// starts no node, and leaves `noos dns` on when `noos dns on` turned it on.
#[test]
fn remove_on_a_device_that_is_not_set_up_does_nothing_at_all() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let mut stopped = Node::new();
    let sudo = SudoStub::new(Refusal::WrongPassword);
    sudo.put_on(&mut stopped);
    stopped.quiet(&["dns", "remove"]);
    assert!(!sudo.ran(), "`noos dns remove` asked for no rights");
    assert!(!stopped.noos_home().exists(), "no node started");

    let net = Network::start();
    let on = Http::serve("on by itself");
    net.this.quiet(&["expose", "on", &on.tcp()]);
    net.this.quiet(&["dns", "on"]);
    net.this
        .until_dns_first_line(&format!("on, answering on {}", net.this.server()));
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(
        net.this.dns().lines().next(),
        Some(format!("on, answering on {}", net.this.server()).as_str()),
        "`noos dns` is still on"
    );
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
}

/// When `sudo` refuses, as when the password is wrong or it is cancelled, `noos dns setup` asks it,
/// fails with `noos dns setup needs administrator rights`, exit 1, and changes nothing.
#[test]
fn setup_without_administrator_rights_changes_nothing() {
    let Some(machine) = Machine::take() else {
        return;
    };
    for refusal in [Refusal::WrongPassword, Refusal::Cancelled] {
        let mut net = Network::start();
        let refused = Http::serve("refused");
        net.this.quiet(&["expose", "refused", &refused.tcp()]);
        let sudo = SudoStub::new(refusal);
        sudo.put_on(&mut net.this);

        net.this.fails(&["dns", "setup"], &needs_rights("setup"));

        assert!(sudo.ran(), "{refusal:?}: `noos dns setup` asked sudo");
        assert_eq!(net.this.dns(), "off\n", "{refusal:?}");
        assert_eq!(
            Snapshot::take(),
            machine.before,
            "{refusal:?}: the device is as it was"
        );
    }
}

/// When `sudo` refuses, `noos dns remove` asks it, fails with `noos dns remove needs administrator
/// rights`, exit 1, and changes nothing: the device stays set up, and `noos dns` on. A node's data
/// directory that isn't there isn't made, nor any folder above it.
#[test]
fn remove_without_administrator_rights_changes_nothing() {
    let Some(machine) = Machine::take() else {
        return;
    };
    for refusal in [Refusal::WrongPassword, Refusal::Cancelled] {
        let mut net = Network::start();
        let kept = Http::serve("still set up");
        net.this.quiet(&["expose", "kept", &kept.tcp()]);
        net.this.setup();
        let expected = listing(&net.this.server(), &[("kept", FIRST, kept.port, true)]);
        net.this.until_dns(&expected);
        until_curl("http://kept.reno.noos/", "still set up");
        let set_up = Snapshot::take();
        let sudo = SudoStub::new(refusal);
        sudo.put_on(&mut net.this);

        net.this.fails(&["dns", "remove"], &needs_rights("remove"));

        assert!(sudo.ran(), "{refusal:?}: `noos dns remove` asked sudo");
        assert_eq!(net.this.dns(), expected, "{refusal:?}");
        assert_eq!(
            Snapshot::take(),
            set_up,
            "{refusal:?}: the device is still set up"
        );
        until_curl("http://kept.reno.noos:8080/", "still set up");

        let mut fresh = Node::new();
        let top = fresh.home.path().join("not");
        let home = top.join("there").join("noos");
        fresh.env("NOOS_HOME", &home.to_string_lossy());
        let sudo = SudoStub::new(refusal);
        sudo.put_on(&mut fresh);
        fresh.fails(&["dns", "remove"], &needs_rights("remove"));
        assert!(sudo.ran(), "{refusal:?}: `noos dns remove` asked sudo");
        assert!(
            !top.exists(),
            "{refusal:?}: {} and the folders under it weren't made",
            top.display()
        );
        assert_eq!(
            Snapshot::take(),
            set_up,
            "{refusal:?}: the device is still set up"
        );

        // The next round starts from a device that isn't set up.
        clean(&machine.before);
    }
}

/// Run `noos <args>` for `node` in a process group of its own, as a terminal's foreground group,
/// wait for it to run `sudo`, then interrupt the whole group, as Ctrl+C at `sudo`'s prompt does;
/// expect it to exit 1, print nothing, and say exactly `stderr`.
#[track_caller]
fn interrupted_at_the_prompt(node: &Node, sudo: &SudoStub, args: &[&str], stderr: &str) {
    let mut command = node.command(args);
    command
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().expect("run the noos binary");
    let deadline = Instant::now() + WAIT;
    while !sudo.ran() {
        assert!(
            Instant::now() < deadline,
            "`noos {}` ran sudo",
            args.join(" ")
        );
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_millis(500));
    assert!(
        run("kill", &["-s", "INT", "--", &format!("-{}", child.id())]).0,
        "interrupt the group"
    );
    let output = child.wait_with_output().expect("wait for noos");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        stderr,
        "`noos {}` said",
        args.join(" ")
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "`noos {}` exit code",
        args.join(" ")
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "",
        "`noos {}` printed",
        args.join(" ")
    );
}

/// Ctrl+C at `sudo`'s prompt, which interrupts the terminal's whole foreground group, noos with
/// `sudo`, is a refusal: `noos dns setup` and `noos dns remove` each fail with their own
/// `needs administrator rights`, exit 1, and change nothing.
#[test]
fn ctrl_c_at_the_prompt_is_a_refusal() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let mut net = Network::start();
    let server = Http::serve("interrupted");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    let refusing = SudoStub::new(Refusal::AtThePrompt);
    refusing.put_on(&mut net.this);

    interrupted_at_the_prompt(
        &net.this,
        &refusing,
        &["dns", "setup"],
        &needs_rights("setup"),
    );
    assert_eq!(net.this.dns(), "off\n");
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");

    let set_up = Network::start();
    let kept = Http::serve("still set up");
    set_up.this.quiet(&["expose", "kept", &kept.tcp()]);
    set_up.this.setup();
    let expected = listing(&set_up.this.server(), &[("kept", FIRST, kept.port, true)]);
    set_up.this.until_dns(&expected);
    let before = Snapshot::take();
    let mut this = set_up.this;
    let refusing = SudoStub::new(Refusal::AtThePrompt);
    refusing.put_on(&mut this);

    interrupted_at_the_prompt(
        &this,
        &refusing,
        &["dns", "remove"],
        &needs_rights("remove"),
    );
    assert_eq!(this.dns(), expected);
    assert_eq!(Snapshot::take(), before, "the device is still set up");
}

/// A step of the machine work that fails is the error, on one line, with what it left and what
/// to run, rather than a refusal of administrator rights; `noos dns` stays off, and `noos dns
/// remove` undoes what was done.
#[test]
fn a_failing_step_says_what_is_left_and_remove_undoes_it() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let mut net = Network::start();
    let server = Http::serve("half set up");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "unit");

    net.this.fails(
        &["dns", "setup"],
        "noos: the unit step failed, as NOOS_TEST_DNS_SETUP_FAIL asks; this device is left \
         partly set up; run `noos dns remove` to undo it\n",
    );

    assert_eq!(net.this.dns(), "off\n");
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(net.this.dns(), "off\n");
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
}

/// Make the node of `node` fail to start, as a broken network record does, and return what puts
/// it back.
fn break_the_node(node: &Node) -> impl FnOnce() {
    let record = node.noos_home().join("network.json");
    let saved = std::fs::read(&record).expect("read the network record");
    std::fs::write(&record, "not a record").expect("break the network record");
    move || std::fs::write(&record, saved).expect("put the network record back")
}

/// Expect `noos <args>` for `node` to exit 1 and print nothing, and its error to be that the node
/// failed to start, followed by `then`.
#[track_caller]
fn fails_to_start_the_node(node: &Node, args: &[&str], then: &str) {
    let output = node.output(args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let expected = format!(
        "noos: the node failed to start; see {}; {then}\n",
        node.noos_home().join("node.log").display()
    );
    assert_eq!(stderr, expected, "`noos {}` said", args.join(" "));
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
}

/// When the node can't start after `noos dns setup` set the device up, it says the device is set
/// up but DNS isn't on, and what to run; once the node can start, `noos dns setup` again turns it
/// on.
#[test]
fn setup_whose_node_cannot_start_says_so_and_runs_again() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let server = Http::serve("after a retry");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.stop();
    let put_back = break_the_node(&net.this);

    fails_to_start_the_node(
        &net.this,
        &["dns", "setup"],
        "this device is set up, but noos dns isn't on; run `noos dns setup` again once the node \
         starts, or `noos dns remove` to undo the setup",
    );
    assert_eq!(
        unit_enabled(),
        (true, "enabled\n".to_owned()),
        "the device is set up"
    );

    put_back();
    net.this.setup();
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    until_curl("http://next.reno.noos/", "after a retry");
}

/// When the node can't start after `noos dns remove` undid the device's setup, it says DNS may
/// still be on, and what to run; once the node can start, `noos dns remove` again turns DNS off.
#[test]
fn remove_whose_node_cannot_start_says_so_and_runs_again() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let server = Http::serve("before a retry");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_curl("http://next.reno.noos/", "before a retry");
    net.this.stop();
    let put_back = break_the_node(&net.this);

    fails_to_start_the_node(
        &net.this,
        &["dns", "remove"],
        "this device's setup is undone, but noos dns may still be on; run `noos dns remove` \
         again once the node starts",
    );
    assert!(!unit_known(), "the device's setup is undone");

    put_back();
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(net.this.dns(), "off\n");
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
}
