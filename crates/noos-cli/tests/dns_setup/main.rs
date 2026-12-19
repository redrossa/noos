//! `noos dns setup` and `noos dns remove` on macOS: the Mac set up to reach the network's
//! services by name, at any port, in any program, and set back.
//!
//! These tests change the Mac: they write `/etc/resolver/noos`, add the loopback addresses
//! `127.77.0.1` to `127.77.0.254`, add a launchd job and firewall rules, and remove them all again.
//! So they need `sudo` without a password, as CI's macOS runners have. Without it they say so on
//! stderr and check nothing, except on CI (`CI` set, as GitHub Actions sets it), where they fail
//! instead. A Mac that has anything `noos dns setup` sets up already, such as a person's own
//! setup, a `/etc/resolver/noos` or a `127.77.x.x` address, is refused the same way: the tests
//! never take away what they didn't make. What they make, they take away again: only that.
//!
//! They are a test binary of their own, rather than part of `tests/cli`, because what they change
//! is the whole Mac's: cargo runs one test binary at a time, so the `noos dns` tests there, which
//! listen on `127.77.x.x` addresses, never see a Mac half set up. Here, each test holds
//! [`Machine`] for as long as it runs, so they run one at a time too, and each one puts the Mac
//! back as it found it when it ends, whether it passed or not.
//!
//! Every node is the `noos` binary's, in a data directory of its own, in local network mode, and
//! answers DNS queries on `127.0.0.1` at a port of its own, `NOOS_DNS_ADDRESS`. Lookups are made
//! as programs make them: by `curl`, by `dscacheutil`, which asks the system's resolver, and by
//! the system's own `scutil --dns`, which lists where the system sends them.
//!
//! The servers behind the names ([`Http`]) are HTTP servers on `127.0.0.1` that answer every
//! request with their label.
//!
//! Choices the issue leaves open, made here:
//!
//! - `noos dns setup` starts the node when none is running, as `noos dns on` does;
//! - while the node can't answer on its DNS address, such as when the port is in use, `noos dns
//!   setup` succeeds all the same and points lookups there, as `noos dns on` succeeds then, and
//!   lookups work once the node answers;
//! - a connection to a port on one of the addresses that no name has reaches nothing: the node
//!   listens only on the addresses of its names, so no program takes it;
//! - the launchd job's plist is in `/Library/LaunchDaemons`, which is where launchd finds the jobs
//!   it starts at every boot, with `RunAtLoad`; the tests run the job again as a boot would, by
//!   `launchctl kickstart`, after taking the loopback addresses away;
//! - the firewall rules that were there stay there, in their order, in the main ruleset and in
//!   every anchor that had rules: rules may be added, in an anchor or around them, and `noos dns
//!   remove` takes them away again, back to the rules there were before, and pf on or off as it
//!   was;
//! - `sudo` is the one first on `PATH`, so the tests of a refused `sudo` put a stub there;
//! - on a Mac that isn't set up, `noos dns remove` does nothing at all: it asks for no rights and
//!   starts no node;
//! - a step of the machine work that fails fails the command with its own error, which says what
//!   is left and to run `noos dns remove`; `NOOS_TEST_DNS_SETUP_FAIL` makes a step fail.

#![cfg(target_os = "macos")]

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::unix::fs::PermissionsExt,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

/// The launchd job that sets up the loopback addresses and the rule for their ports at boot.
const LABEL: &str = "com.github.redrossa.noos.loopback";

/// Where `noos dns setup` sends the lookups of names ending in `.noos`.
const RESOLVER: &str = "/etc/resolver/noos";

/// The folder launchd starts the system's jobs from at every boot.
const LAUNCH_DAEMONS: &str = "/Library/LaunchDaemons/";

/// The copy of noos the launchd job runs, owned by root.
const HELPER: &str = "/Library/PrivilegedHelperTools/com.github.redrossa.noos.loopback";

/// Where the setup keeps what undoes it.
const STATE_DIR: &str = "/Library/Application Support/noos";

/// The pf anchor the setup's rules are in.
const ANCHOR: &str = "com.apple/noos";

/// How long a test waits for something to happen after the command that causes it, and for bytes
/// to arrive.
const WAIT: Duration = Duration::from_secs(10);

/// How long one attempt to reach something waits, so a test tries again within [`WAIT`].
const ATTEMPT: Duration = Duration::from_secs(2);

/// The first and the last loopback address `noos dns setup` adds.
const FIRST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);
const LAST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 254);

/// The message of a refused `sudo`, for `noos dns <action>`.
fn needs_rights(action: &str) -> String {
    format!("noos: noos dns {action} needs administrator rights\n")
}

/// The loopback addresses `noos dns setup` adds: `127.77.0.1` to `127.77.0.254`.
fn added() -> BTreeSet<Ipv4Addr> {
    (u32::from(FIRST)..=u32::from(LAST))
        .map(Ipv4Addr::from)
        .collect()
}

/// Whether `address` is in `127.77.0.0/16`, the addresses `noos dns` gives names.
fn is_noos(address: Ipv4Addr) -> bool {
    address.octets()[..2] == [127, 77]
}

fn on_ci() -> bool {
    std::env::var_os("CI").is_some_and(|value| !value.is_empty())
}

// --- Commands on the Mac --------------------------------------------------------------------

/// Run `program` with `args`, and return whether it exited 0 and its stdout. Its stderr, such as
/// pfctl's notes about ALTQ, is left out.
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

/// The IPv4 addresses `lo0` has, from `ifconfig lo0`.
fn loopback() -> BTreeSet<Ipv4Addr> {
    run("ifconfig", &["lo0"])
        .1
        .lines()
        .filter_map(|line| line.trim().strip_prefix("inet "))
        .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .collect()
}

/// Whether `launchctl print` shows that the job has run at least once and isn't running now.
fn job_settled(shown: &str) -> bool {
    let field = |name: &str| {
        shown
            .lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix(" = "))
            .map(str::trim)
    };
    field("state") == Some("not running")
        && field("runs").and_then(|runs| runs.parse::<u32>().ok()) >= Some(1)
}

/// What `launchctl print` shows for the job, or `None` when launchd has no such job.
fn job() -> Option<String> {
    let (ok, shown) = sudo(&["launchctl", "print", &format!("system/{LABEL}")]);
    ok.then_some(shown)
}

/// The plist launchd loaded the job from, from the `path = ` line `launchctl print` shows.
fn job_path() -> Option<PathBuf> {
    job()?
        .lines()
        .find_map(|line| line.trim().strip_prefix("path = ").map(PathBuf::from))
}

/// The settings `scutil --dns` shows for the resolver of the domain `noos`, as `(key, value)`:
/// `nameserver[0]`, `port`, and so on. `None` when the system has no resolver for it.
fn noos_resolver() -> Option<BTreeMap<String, String>> {
    let shown = run("scutil", &["--dns"]).1;
    let mut blocks: Vec<BTreeMap<String, String>> = Vec::new();
    for line in shown.lines() {
        let line = line.trim();
        if line.starts_with("resolver #") {
            blocks.push(BTreeMap::new());
        } else if let (Some(block), Some((key, value))) = (blocks.last_mut(), line.split_once(':'))
        {
            block.insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    blocks
        .into_iter()
        .find(|block| block.get("domain").map(String::as_str) == Some("noos"))
}

/// The IPv4 addresses the system's resolver gives `name`, as `dscacheutil -q host` shows them.
fn looked_up(name: &str) -> Vec<String> {
    run("dscacheutil", &["-q", "host", "-a", "name", name])
        .1
        .lines()
        .filter_map(|line| line.trim().strip_prefix("ip_address:"))
        .map(|address| address.trim().to_owned())
        .collect()
}

/// Wait up to 10 seconds for the system's resolver to give `name` exactly `address`.
#[track_caller]
fn until_looked_up(name: &str, address: Ipv4Addr) {
    let expected = vec![address.to_string()];
    let deadline = Instant::now() + WAIT;
    loop {
        let found = looked_up(name);
        if found == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`dscacheutil -q host -a name {name}` shows {found:?}, not {expected:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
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

/// Expect no connection to `addr` to be made: refused, or never answered.
#[track_caller]
fn unreachable(addr: SocketAddr) {
    assert!(
        TcpStream::connect_timeout(&addr, ATTEMPT).is_err(),
        "a connection to {addr} is made"
    );
}

/// Expect a connection to `addr` not to reach the server that answers with `label`: refused,
/// never answered, or taken by another program, such as one listening on every address at
/// that port, as `sshd` does at 22.
#[track_caller]
fn not_reached(addr: SocketAddr, label: &str) {
    assert_ne!(
        get(addr).as_deref(),
        Ok(label),
        "a connection to {addr} reaches {label:?}"
    );
}

// --- The Mac, one test at a time --------------------------------------------------------------

/// Held by each test for as long as it runs: see the module's documentation.
static MACHINE: Mutex<()> = Mutex::new(());

/// The Mac, held by one test, and as it was when that test took it. Dropping it puts back what
/// was left: see [`clean`].
struct Machine {
    before: Snapshot,
    _held: MutexGuard<'static, ()>,
}

impl Machine {
    /// The Mac, once no other test holds it, or `None` when this test can't change it: see the
    /// module's documentation.
    fn take() -> Option<Self> {
        let held = MACHINE.lock().unwrap_or_else(PoisonError::into_inner);

        if !sudo(&["true"]).0 {
            assert!(
                !on_ci(),
                "CI's macOS runners have sudo without a password, which these tests need"
            );
            eprintln!("skipped: these tests change the Mac, and need sudo without a password");
            return None;
        }
        if is_set_up() {
            assert!(
                !on_ci(),
                "this Mac has something `noos dns setup` sets up already, which these tests \
                 would take away: they refuse to run on it"
            );
            eprintln!(
                "skipped: this Mac has something `noos dns setup` sets up already, which these \
                 tests would take away"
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

/// Whether anything `noos dns setup` sets up is there.
fn is_set_up() -> bool {
    Path::new(RESOLVER).exists()
        || job().is_some()
        || loopback().into_iter().any(is_noos)
        || !noos_files().is_empty()
}

/// The files `noos dns setup` makes that are there: the job's plist and program, and what the
/// setup keeps.
fn noos_files() -> BTreeSet<PathBuf> {
    [
        PathBuf::from(format!("{LAUNCH_DAEMONS}{LABEL}.plist")),
        PathBuf::from(HELPER),
    ]
    .into_iter()
    .chain(
        [
            "dns-setup.state",
            "dns-setup.lock",
            "dns-setup-port",
            "resolver-noos",
        ]
        .into_iter()
        .map(|file| Path::new(STATE_DIR).join(file)),
    )
    .filter(|path| path.exists())
    .collect()
}

/// Whether pf is on, from `pfctl -s info`: `Enabled`, `Disabled`, or `unknown`.
fn pf_status() -> String {
    sudo(&["pfctl", "-s", "info"])
        .1
        .lines()
        .find_map(|line| line.strip_prefix("Status:"))
        .and_then(|status| status.split_whitespace().next())
        .unwrap_or("unknown")
        .to_owned()
}

/// Take away what the test made that is left on the Mac, and nothing `before` had: the launchd
/// job and the files of the setup, the resolver, the `127.77.x.x` loopback addresses, and the rules
/// on `127.77.x.x` addresses in any pf anchor that had no rules; then empty the system's DNS
/// cache, so no test sees another's answers.
///
/// The setup's own undo runs first, as root, when the test left its state: it releases the pf
/// enable reference the setup holds and puts back the main ruleset and the resolver it found,
/// which no one else knows. What is left after it, as after a failed test, goes by hand.
fn clean(before: &Snapshot) {
    let state = Path::new(STATE_DIR).join("dns-setup.state");
    if state.exists() && !before.noos_files.contains(&state) {
        sudo(&[env!("CARGO_BIN_EXE_noos"), "dns", "remove", "--apply"]);
    }
    if before.job.is_none() {
        let plist = job_path();
        sudo(&["launchctl", "bootout", &format!("system/{LABEL}")]);
        if let Some(plist) = plist {
            sudo(&["rm", "-f", &plist.to_string_lossy()]);
        }
    }
    for file in noos_files() {
        if !before.noos_files.contains(&file) {
            sudo(&["rm", "-f", &file.to_string_lossy()]);
        }
    }
    if !before.resolvers.contains("noos") {
        sudo(&["rm", "-f", RESOLVER]);
    }
    for address in loopback() {
        if is_noos(address) && !before.loopback.contains(&address) {
            sudo(&["ifconfig", "lo0", "-alias", &address.to_string()]);
        }
    }
    for anchor in pf_anchors() {
        if !before.rules.contains_key(&anchor)
            && pf_rules(&anchor)
                .iter()
                .any(|rule| rule.contains("127.77."))
        {
            sudo(&["pfctl", "-a", &anchor, "-F", "all"]);
        }
    }
    sudo(&["dscacheutil", "-flushcache"]);
    sudo(&["killall", "-HUP", "mDNSResponder"]);
}

/// Every pf anchor, as its path, with `""` for the main ruleset first.
fn pf_anchors() -> Vec<String> {
    let mut anchors = vec![String::new()];
    anchors.extend(
        sudo(&["pfctl", "-s", "Anchors", "-v"])
            .1
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned),
    );
    anchors
}

/// The translation rules, then the filter rules, of `anchor`, or of the main ruleset for `""`,
/// one line each, as `pfctl -s nat` and `pfctl -s rules` show them.
fn pf_rules(anchor: &str) -> Vec<String> {
    let mut rules = Vec::new();
    for kind in ["nat", "rules"] {
        let mut args = vec!["pfctl"];
        if !anchor.is_empty() {
            args.extend(["-a", anchor]);
        }
        args.extend(["-s", kind]);
        rules.extend(
            sudo(&args)
                .1
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| format!("{kind}: {line}")),
        );
    }
    rules
}

/// What the tests check is kept, or put back, on the Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    /// `/etc/pf.conf`, the firewall's settings at boot.
    pf_conf: String,
    /// Whether pf is on, from `pfctl -s info`.
    pf_status: String,
    /// The rules of the main ruleset, `""`, and of every anchor that has any.
    rules: BTreeMap<String, Vec<String>>,
    /// The application firewall's settings.
    app_firewall: Vec<String>,
    /// The files in `/etc/resolver`.
    resolvers: BTreeSet<String>,
    /// The IPv4 addresses of `lo0`.
    loopback: BTreeSet<Ipv4Addr>,
    /// What the launchd job is, if there is one.
    job: Option<PathBuf>,
    /// The files `noos dns setup` makes that are there.
    noos_files: BTreeSet<PathBuf>,
    /// The addresses `localhost`, a name that doesn't end in `.noos`, has.
    localhost: String,
}

impl Snapshot {
    fn take() -> Self {
        let pf_status = pf_status();
        let firewall = "/usr/libexec/ApplicationFirewall/socketfilterfw";
        Self {
            pf_conf: std::fs::read_to_string("/etc/pf.conf").unwrap_or_default(),
            pf_status,
            rules: pf_anchors()
                .into_iter()
                .map(|anchor| {
                    let rules = pf_rules(&anchor);
                    (anchor, rules)
                })
                .filter(|(_, rules)| !rules.is_empty())
                .collect(),
            app_firewall: ["--getglobalstate", "--getblockall", "--getstealthmode"]
                .into_iter()
                .map(|setting| run(firewall, &[setting]).1)
                .collect(),
            resolvers: std::fs::read_dir("/etc/resolver").map_or_else(
                |_| BTreeSet::new(),
                |entries| {
                    entries
                        .filter_map(Result::ok)
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .collect()
                },
            ),
            loopback: loopback(),
            job: job().map(|_| job_path().unwrap_or_default()),
            noos_files: noos_files(),
            localhost: run("dscacheutil", &["-q", "host", "-a", "name", "localhost"]).1,
        }
    }

    /// Expect `self`, taken after `noos dns setup`, to have kept everything `before` had: the
    /// firewall's settings and every rule there was, in its order, with the resolver for `.noos`,
    /// the loopback addresses and the job added.
    #[track_caller]
    fn kept(&self, before: &Snapshot) {
        assert_eq!(self.pf_conf, before.pf_conf, "/etc/pf.conf is as it was");
        for (anchor, rules) in &before.rules {
            let now = self.rules.get(anchor).cloned().unwrap_or_default();
            let mut left = now.iter();
            assert!(
                rules.iter().all(|rule| left.any(|kept| kept == rule)),
                "the rules of the pf anchor {anchor:?} were:\n{}\nand are now:\n{}",
                rules.join("\n"),
                now.join("\n"),
            );
        }
        assert_eq!(
            self.app_firewall, before.app_firewall,
            "the application firewall's settings are as they were"
        );
        let mut resolvers = before.resolvers.clone();
        resolvers.insert("noos".to_owned());
        assert_eq!(self.resolvers, resolvers, "the files in /etc/resolver");
        let mut addresses = before.loopback.clone();
        addresses.extend(added());
        assert_eq!(self.loopback, addresses, "the addresses of lo0");
        assert!(self.job.is_some(), "launchd has the job {LABEL}");
        assert_eq!(
            self.localhost, before.localhost,
            "`localhost` resolves as before"
        );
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
        let port = FIRST + (start + NEXT.fetch_add(1, Ordering::SeqCst)) % COUNT;
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
            && UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
        {
            return port;
        }
    }
}

/// A node, the `noos` binary's, in a data directory of its own and local network mode. Dropping
/// it stops it.
struct Node {
    home: TempDir,
    envs: Vec<(String, String)>,
    /// The noos binary its commands run: the build's, unless a test gives it another.
    exe: PathBuf,
    /// The most files each of its commands, and the node they start, may have open.
    files: Option<u32>,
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
            files: None,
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
    fn dns_port(&self) -> String {
        self.server()
            .rsplit_once(':')
            .map(|(_, port)| port.to_owned())
            .expect("a port")
    }

    /// `noos <args>` for this node.
    fn command(&self, args: &[&str]) -> Command {
        let mut limits = Vec::new();
        if let Some(files) = self.files {
            limits.push(format!("ulimit -n {files}"));
        }
        if let Some(umask) = self.umask {
            limits.push(format!("umask {umask:03o}"));
        }
        let mut command = if limits.is_empty() {
            Command::new(&self.exe)
        } else {
            let mut command = Command::new("/bin/sh");
            command
                .arg("-c")
                .arg(format!("{} && exec \"$0\" \"$@\"", limits.join(" && ")))
                .arg(&self.exe);
            command
        };
        command
            .args(args)
            .env("NOOS_HOME", self.noos_home())
            .env("NOOS_NETWORK", "local")
            .env_remove("NOOS_DNS_ADDRESS")
            .env_remove("NOOS_TEST_DNS_ADDRESSES")
            .stdin(Stdio::null());
        for (key, value) in &self.envs {
            command.env(key, value);
        }
        command
    }

    /// Its `NOOS_HOME`, which nothing creates until a node starts.
    fn noos_home(&self) -> PathBuf {
        self.home.path().join("noos")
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

/// An HTTP server on `127.0.0.1` at a port of its own, that answers every request with its label.
/// Dropping it stops it.
struct Http {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Http {
    fn serve(label: &'static str) -> Self {
        Self::serve_on(free_port(), label)
    }

    /// The same, at `port`, which nothing else may listen on.
    fn serve_on(port: u16, label: &'static str) -> Self {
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

/// Read a request's head from `stream`, and answer it with `label`.
fn answer(mut stream: TcpStream, label: &str) {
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

impl Drop for Http {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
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

/// `addr` at `port`.
fn at(address: Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr::from((address, port))
}

/// Ports to try besides a service's own: the one `curl` uses with none, and others from all over.
fn other_ports() -> Vec<u16> {
    vec![80, 1, 22, 443, 8080, 65535, free_port()]
}

// --- The tests --------------------------------------------------------------------------------

/// After `noos dns setup`, which prints nothing, a service exposed on this node is reached by
/// name with `curl`, at no port, at its own port, and at any other port; the system's resolver
/// gives its name the address `noos dns` lists for it; and `noos dns` is on, the service listening
/// at that address.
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

/// The same for a service exposed on a member, and the address the resolver gives its name is the
/// one `noos dns` lists for it.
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
        .until_dns(&listing(&net.this.server(), &[("a", FIRST, a.port, false)]));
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
    }
}

/// `noos dns setup` returns once the launchd job has run the work it runs at load and ended, so
/// nothing of the setup changes the Mac after it: a run left over would add back an address taken
/// away after the setup, as a boot's would.
#[test]
fn setup_returns_once_its_job_ran() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();

    net.this.setup();

    let shown = job().expect("launchd has the job");
    assert!(
        job_settled(&shown),
        "the job ran and ended before the setup returned: {shown}"
    );
}

/// The value at `key` in the plist at `path`, as `plutil -extract <KEY> raw` prints it.
fn plist_value(path: &Path, key: &str) -> String {
    sudo(&[
        "plutil",
        "-extract",
        key,
        "raw",
        "-o",
        "-",
        &path.to_string_lossy(),
    ])
    .1
    .trim()
    .to_owned()
}

/// What `noos dns setup` sets up is the Mac's: the lookups of `.noos` names go to the node's DNS
/// address, set in `/etc/resolver/noos`; `lo0` has `127.77.0.1` to `127.77.0.254` and no other
/// `127.77.x.x` address; and launchd has the job `com.github.redrossa.noos.loopback`, from a plist
/// it starts at every boot, which sets the addresses up again when it runs.
#[test]
fn setup_is_kept_by_macos() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    // This node's commands, and the node itself, run a copy of noos, which goes away after the
    // setup, as when the CLI is moved or uninstalled: what runs at boot is the Mac's own copy.
    let copy = tempfile::tempdir().expect("a folder for a copy of noos");
    let exe = copy.path().join("noos");
    std::fs::copy(env!("CARGO_BIN_EXE_noos"), &exe).expect("copy noos");
    let mut net = Network::start_with(|node| node.exe = exe.clone());
    let server = Http::serve("kept by macos");
    net.this.quiet(&["expose", "kept", &server.tcp()]);

    net.this.setup();

    std::fs::remove_file(&exe).expect("remove the copy of noos");
    net.this.exe = PathBuf::from(env!("CARGO_BIN_EXE_noos"));
    assert!(Path::new(RESOLVER).is_file(), "{RESOLVER} is there");
    let resolver = noos_resolver().expect("the system has a resolver for .noos");
    assert_eq!(
        resolver.get("nameserver[0]").map(String::as_str),
        Some("127.0.0.1"),
        "the resolver for .noos: {resolver:?}"
    );
    assert_eq!(
        resolver.get("port"),
        Some(&net.this.dns_port()),
        "the resolver for .noos: {resolver:?}"
    );

    let addresses: BTreeSet<Ipv4Addr> = loopback().into_iter().filter(|a| is_noos(*a)).collect();
    assert_eq!(addresses, added(), "the 127.77.x.x addresses of lo0");

    assert!(job().is_some(), "`launchctl print system/{LABEL}` shows it");
    let plist = job_path().expect("launchd says where the job's plist is");
    assert!(
        plist.starts_with(LAUNCH_DAEMONS) && plist.is_file(),
        "the job's plist, {}, is in {LAUNCH_DAEMONS}",
        plist.display()
    );
    assert_eq!(
        plist_value(&plist, "RunAtLoad"),
        "true",
        "launchd runs the job at every boot"
    );

    // What the job runs is a copy of noos only root can change, not the one the user ran.
    assert_eq!(
        plist_value(&plist, "ProgramArguments.0"),
        HELPER,
        "the job runs {HELPER}"
    );
    let helper = std::fs::metadata(HELPER).expect("the job's program is there");
    assert_eq!(
        std::os::unix::fs::MetadataExt::uid(&helper),
        0,
        "{HELPER} is root's"
    );
    assert_eq!(
        helper.permissions().mode() & 0o022,
        0,
        "only root can write to {HELPER}"
    );

    // As at boot, the addresses and the rules for their ports aren't there until the job runs.
    for address in added() {
        sudo(&["ifconfig", "lo0", "-alias", &address.to_string()]);
    }
    sudo(&["pfctl", "-a", ANCHOR, "-F", "nat"]);
    let left: Vec<Ipv4Addr> = loopback().into_iter().filter(|a| is_noos(*a)).collect();
    assert!(
        left.is_empty(),
        "the test took the addresses away: {left:?}"
    );
    assert!(
        pf_rules(ANCHOR).is_empty(),
        "the test took the rules for the ports away"
    );
    assert!(
        sudo(&["launchctl", "kickstart", "-k", &format!("system/{LABEL}")]).0,
        "launchd runs the job"
    );
    let deadline = Instant::now() + WAIT;
    loop {
        let addresses: BTreeSet<Ipv4Addr> =
            loopback().into_iter().filter(|a| is_noos(*a)).collect();
        if addresses == added() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the job set up {} of the 254 addresses",
            addresses.len()
        );
        thread::sleep(Duration::from_millis(100));
    }
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("kept", FIRST, server.port, true)],
    ));
    for port in [server.port].into_iter().chain(other_ports()) {
        until_curl(&format!("http://kept.reno.noos:{port}/"), "kept by macos");
    }
}

/// Firewall rules and settings that were on the Mac before stay as they were, names that don't
/// end in `.noos` resolve as before, and connections to other loopback addresses, and to
/// `127.0.0.1` at a service's own port, go where they went before.
#[test]
fn setup_leaves_the_firewall_and_other_loopback_connections_alone() {
    let Some(machine) = Machine::take() else {
        return;
    };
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
    Snapshot::take().kept(&machine.before);

    let localhost = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port));
    assert_eq!(get(localhost).as_deref(), Ok("the server itself"));
    let elsewhere = SocketAddr::from((Ipv4Addr::LOCALHOST, other.port));
    assert_eq!(get(elsewhere).as_deref(), Ok("another server"));
    // The test's own listener at a port of its own gets the connection itself.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a listener");
    let addr = listener.local_addr().expect("its address");
    let _client = TcpStream::connect_timeout(&addr, WAIT).expect("connect to the listener");
    listener
        .accept()
        .expect("the listener takes the connection");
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
    until_curl("http://first.reno.noos/", "before the restart");

    net.this.stop();
    let port = free_port();
    net.this.answer_on(port);
    net.this.setup();

    let resolver = noos_resolver().expect("the system has a resolver for .noos");
    assert_eq!(
        resolver.get("port"),
        Some(&port.to_string()),
        "the resolver for .noos: {resolver:?}"
    );
    let second = Http::serve("after the restart");
    net.this.quiet(&["expose", "second", &second.tcp()]);
    net.this.until_dns(&listing(
        &net.this.server(),
        &[
            ("first", FIRST, first.port, true),
            ("second", Ipv4Addr::new(127, 77, 0, 2), second.port, true),
        ],
    ));
    until_looked_up("second.reno.noos", Ipv4Addr::new(127, 77, 0, 2));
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
    let held = net.this.dns_port().parse::<u16>().expect("a port");
    let busy = Http::serve("answered while held");
    net.this.quiet(&["expose", "held", &busy.tcp()]);
    // DNS is off, so the node doesn't listen there yet, and something else takes the port first.
    let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, held)).expect("hold the DNS port, TCP");
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, held)).expect("hold the DNS port, UDP");

    net.this.setup();

    net.this
        .until_dns_first_line(&format!("on, not answering on {}", net.this.server()));
    let resolver = noos_resolver().expect("the system has a resolver for .noos");
    assert_eq!(
        resolver.get("port"),
        Some(&held.to_string()),
        "the resolver for .noos: {resolver:?}"
    );

    drop((tcp, udp));
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("held", FIRST, busy.port, true)],
    ));
    until_looked_up("held.reno.noos", FIRST);
    until_curl("http://held.reno.noos/", "answered while held");
}

/// `noos dns remove` prints nothing, undoes everything `noos dns setup` did, the loopback
/// addresses included, and turns `noos dns` off.
#[test]
fn remove_undoes_everything_setup_did() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let gone = Http::serve("before the remove");
    net.this.quiet(&["expose", "gone", &gone.tcp()]);
    net.this.setup();
    until_curl("http://gone.reno.noos/", "before the remove");
    let plist = job_path().expect("launchd says where the job's plist is");

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(net.this.dns(), "off\n");
    assert!(!Path::new(RESOLVER).exists(), "{RESOLVER} is gone");
    assert!(
        noos_resolver().is_none(),
        "the system has no resolver for .noos"
    );
    assert!(job().is_none(), "launchd has no job {LABEL}");
    assert!(!plist.exists(), "{} is gone", plist.display());
    assert!(!Path::new(HELPER).exists(), "{HELPER} is gone");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
    for port in [gone.port].into_iter().chain(other_ports()) {
        unreachable(at(FIRST, port));
    }
}

/// On a Mac that isn't set up, `noos dns remove` changes nothing, prints nothing and succeeds.
#[test]
fn remove_on_a_mac_that_is_not_set_up_changes_nothing() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let net = Network::start();

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(net.this.dns(), "off\n");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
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
            "{refusal:?}: the Mac is as it was"
        );
    }
}

/// When `sudo` refuses, `noos dns remove` asks it, fails with `noos dns remove needs administrator
/// rights`, exit 1, and changes nothing: the Mac stays set up, and `noos dns` on.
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
            "{refusal:?}: the Mac is still set up"
        );
        until_curl("http://kept.reno.noos:8080/", "still set up");

        // The next round starts from a Mac that isn't set up.
        clean(&machine.before);
    }
}

/// On a Mac, a name whose address is above `127.77.0.254` shows `not listening`, and no port of
/// that address reaches it, while the name at `127.77.0.254` is reached at any port.
#[test]
fn an_address_above_127_77_0_254_is_not_listening_on_a_mac() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    // `lo0` has the address above the last for some other reason: the node listens on it no
    // more than on one `lo0` doesn't have.
    let beyond = Ipv4Addr::new(127, 77, 0, 255);
    assert!(
        sudo(&["ifconfig", "lo0", "alias", &beyond.to_string()]).0,
        "add {beyond} to lo0"
    );
    let net = Network::start_with(|node| node.env("NOOS_TEST_DNS_ADDRESSES", "127.77.0.254"));
    let (last, above) = (Http::serve("the last address"), Http::serve("above it"));
    net.this.quiet(&["expose", "last", &last.tcp()]);
    net.this.quiet(&["expose", "above", &above.tcp()]);
    net.this.setup();

    let expected = listing(
        &net.this.server(),
        &[
            ("above", beyond, above.port, false),
            ("last", LAST, last.port, true),
        ],
    );
    net.this.until_dns(&expected);
    until_curl("http://last.reno.noos/", "the last address");
    for port in [last.port].into_iter().chain(other_ports()) {
        until_answered(at(LAST, port), "the last address");
    }
    // `lo0` has the address, so a program listening on every address at a port, such as `sshd`
    // at 22, takes a connection to it there; none reaches the name's server.
    for port in [above.port].into_iter().chain(other_ports()) {
        not_reached(at(beyond, port), "above it");
    }
    assert_eq!(net.this.dns(), expected);
}

/// On a Mac with no node and no files of noos's, a refused `sudo` leaves it so: `noos dns setup`
/// asks for administrator rights before it starts a node, says nothing of what `sudo` said, and
/// fails with `noos dns setup needs administrator rights`.
#[test]
fn setup_refused_on_a_fresh_mac_starts_no_node() {
    let Some(machine) = Machine::take() else {
        return;
    };
    for refusal in [Refusal::WrongPassword, Refusal::Cancelled] {
        let mut node = Node::new();
        let sudo = SudoStub::new(refusal);
        sudo.put_on(&mut node);

        node.fails(&["dns", "setup"], &needs_rights("setup"));

        assert!(sudo.ran(), "{refusal:?}: `noos dns setup` asked sudo");
        assert!(
            !node.noos_home().exists(),
            "{refusal:?}: no node started, and nothing of noos's was written"
        );
        assert_eq!(
            Snapshot::take(),
            machine.before,
            "{refusal:?}: the Mac is as it was"
        );
    }
}

/// On a Mac that isn't set up, `noos dns remove` does nothing at all: it asks for no rights,
/// starts no node, and leaves `noos dns` on when `noos dns on` turned it on.
#[test]
fn remove_on_a_mac_that_is_not_set_up_does_nothing_at_all() {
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
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

/// A `/etc/resolver/noos` and setup addresses `lo0` had before `noos dns setup` are there again,
/// as they were, after `noos dns remove`.
#[test]
fn setup_and_remove_keep_a_resolver_and_addresses_that_were_there() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let theirs = "nameserver 127.0.0.53\nport 53\n";
    assert!(sudo(&["mkdir", "-p", "/etc/resolver"]).0);
    assert!(
        sudo(&[
            "sh",
            "-c",
            &format!("printf '{}' > {RESOLVER}", theirs.replace('\n', "\\n"))
        ])
        .0,
        "write {RESOLVER}"
    );
    let kept = Ipv4Addr::new(127, 77, 0, 9);
    assert!(sudo(&["ifconfig", "lo0", "alias", &kept.to_string()]).0);
    let before = Snapshot::take();

    let net = Network::start();
    let server = Http::serve("over theirs");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_curl("http://next.reno.noos/", "over theirs");
    net.this.quiet(&["dns", "remove"]);

    assert_eq!(
        std::fs::read_to_string(RESOLVER).ok().as_deref(),
        Some(theirs),
        "{RESOLVER} is as it was"
    );
    assert!(loopback().contains(&kept), "lo0 still has {kept}");
    assert_eq!(Snapshot::take(), before, "the Mac is as it was");
}

/// pf held on by another program stays on through `noos dns setup`, again, and `noos dns remove`,
/// and goes back to how it was once that program lets go: the setup holds and releases only its
/// own reference.
#[test]
fn setup_and_remove_leave_pf_on_for_another_program() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let enabled = Command::new("sudo")
        .args(["-n", "pfctl", "-E"])
        .stdin(Stdio::null())
        .output()
        .expect("run pfctl -E");
    let token = String::from_utf8_lossy(&enabled.stderr)
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == "Token").then(|| value.trim().to_owned())
        })
        .expect("pfctl -E says its reference");

    let net = Network::start();
    let server = Http::serve("with another pf user");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    for _ in 0..2 {
        net.this.setup();
        net.this.setup();
        until_curl("http://next.reno.noos/", "with another pf user");
        net.this.quiet(&["dns", "remove"]);
        assert_eq!(
            pf_status(),
            "Enabled",
            "pf is still on for the other program"
        );
    }

    assert!(sudo(&["pfctl", "-X", &token]).0, "release the reference");
    assert_eq!(pf_status(), machine.before.pf_status, "pf is as it was");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

/// `/etc/resolver/noos` has the numeric address the node answers on: `127.0.0.1` for
/// `localhost`, and `::1` for `[::1]`, after the node restarts there; and lookups go there.
#[test]
fn setup_points_lookups_at_the_numeric_address_of_the_host() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let first = free_port();
    let mut net =
        Network::start_with(|node| node.env("NOOS_DNS_ADDRESS", &format!("localhost:{first}")));
    let server = Http::serve("by number");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();

    let resolver = noos_resolver().expect("the system has a resolver for .noos");
    assert_eq!(
        resolver.get("nameserver[0]").map(String::as_str),
        Some("127.0.0.1"),
        "{resolver:?}"
    );
    assert_eq!(
        resolver.get("port"),
        Some(&first.to_string()),
        "{resolver:?}"
    );
    until_looked_up("next.reno.noos", FIRST);

    net.this.stop();
    let second = free_port();
    net.this.env("NOOS_DNS_ADDRESS", &format!("[::1]:{second}"));
    net.this.setup();

    let resolver = noos_resolver().expect("the system has a resolver for .noos");
    assert_eq!(
        resolver.get("nameserver[0]").map(String::as_str),
        Some("::1"),
        "{resolver:?}"
    );
    assert_eq!(
        resolver.get("port"),
        Some(&second.to_string()),
        "{resolver:?}"
    );
    until_looked_up("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "by number");
}

/// Other programs' listeners on `127.0.0.1`, at any port, get none of the connections to a
/// service's address, before and after the node restarts.
#[test]
fn listeners_of_other_programs_on_localhost_get_none_of_the_connections() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let others: Vec<TcpListener> = [40_000, 40_001, 40_254]
        .into_iter()
        .filter_map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok())
        .collect();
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
        other
            .set_nonblocking(true)
            .expect("a listener that doesn't wait");
        assert!(
            other.accept().is_err(),
            "the listener on {:?} took a connection",
            other.local_addr()
        );
    }
}

/// A node that may have only 256 files open serves its names with `noos dns on`, holding no ports
/// of `127.0.0.1` for them, and after `noos dns setup`, at any port.
#[test]
fn a_node_with_256_files_serves_with_dns_on_and_after_setup() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start_with(|node| node.files = Some(256));
    let server = Http::serve("few files");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    // The ports of 127.0.0.1 the node took for setup connections before: those free now stay
    // free.
    let free: Vec<u16> = (40_000..=40_254)
        .filter(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).is_ok())
        .collect();
    net.this.quiet(&["dns", "on"]);
    net.this
        .until_dns_first_line(&format!("on, answering on {}", net.this.server()));
    thread::sleep(Duration::from_secs(2));
    for port in free {
        assert!(
            TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok(),
            "something holds 127.0.0.1:{port}"
        );
    }

    net.this.setup();
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    for port in [server.port].into_iter().chain(other_ports()) {
        until_curl(&format!("http://next.reno.noos:{port}/"), "few files");
    }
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
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "firewall");

    net.this.fails(
        &["dns", "setup"],
        "noos: the firewall step failed, as NOOS_TEST_DNS_SETUP_FAIL asks; this Mac is left \
         partly set up; run `noos dns remove` to undo it\n",
    );

    assert_eq!(net.this.dns(), "off\n");
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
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
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");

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
    assert_eq!(Snapshot::take(), before, "the Mac is still set up");
}

/// Changing the time zone, which a laptop does as it travels, doesn't keep `noos dns remove`
/// from releasing the pf enable reference the setup holds: pf goes back to how it was.
#[test]
fn remove_releases_pf_after_the_time_zone_changes() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let zone = TimeZone::take();
    let net = Network::start();
    let server = Http::serve("elsewhere");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_curl("http://next.reno.noos/", "elsewhere");

    zone.change();
    net.this.quiet(&["dns", "remove"]);

    assert_eq!(pf_status(), machine.before.pf_status, "pf is as it was");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

/// The Mac's time zone, `/etc/localtime`, as it was when taken, put back when dropped.
struct TimeZone {
    before: PathBuf,
}

impl TimeZone {
    fn take() -> Self {
        Self {
            before: std::fs::read_link("/etc/localtime").expect("/etc/localtime is a link"),
        }
    }

    /// Change it to a zone other than the one it was.
    fn change(&self) {
        let zone = if self.before.to_string_lossy().contains("Tokyo") {
            "/usr/share/zoneinfo/America/New_York"
        } else {
            "/usr/share/zoneinfo/Asia/Tokyo"
        };
        assert!(
            sudo(&["ln", "-sf", zone, "/etc/localtime"]).0,
            "change the time zone"
        );
    }
}

impl Drop for TimeZone {
    fn drop(&mut self) {
        sudo(&[
            "ln",
            "-sf",
            &self.before.to_string_lossy(),
            "/etc/localtime",
        ]);
    }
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

/// When the node can't start after `noos dns setup` set the Mac up, it says the Mac is set up but
/// DNS isn't on, and what to run; once the node can start, `noos dns setup` again turns it on.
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
        "this Mac is set up, but noos dns isn't on; run `noos dns setup` again once the node \
         starts, or `noos dns remove` to undo the setup",
    );
    assert!(job().is_some(), "the Mac is set up");

    put_back();
    net.this.setup();
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    until_curl("http://next.reno.noos/", "after a retry");
}

/// When the node can't start after `noos dns remove` undid the Mac's setup, it says DNS may still
/// be on, and what to run; once the node can start, `noos dns remove` again turns DNS off.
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
        "this Mac's setup is undone, but noos dns may still be on; run `noos dns remove` again \
         once the node starts",
    );
    assert!(job().is_none(), "the Mac's setup is undone");

    put_back();
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(net.this.dns(), "off\n");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

/// A removal that fails after it put a `/etc/resolver/noos` that was there before back leaves it
/// there, and so does the removal run again, which finishes.
#[test]
fn remove_run_again_after_a_failure_keeps_the_resolver_that_was_there() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let theirs = "nameserver 127.0.0.53\nport 53\n";
    assert!(sudo(&["mkdir", "-p", "/etc/resolver"]).0);
    assert!(
        sudo(&[
            "sh",
            "-c",
            &format!("printf '{}' > {RESOLVER}", theirs.replace('\n', "\\n"))
        ])
        .0,
        "write {RESOLVER}"
    );
    let before = Snapshot::take();
    let mut net = Network::start();
    let server = Http::serve("twice");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_curl("http://next.reno.noos/", "twice");

    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "addresses");
    net.this.fails(
        &["dns", "remove"],
        "noos: the addresses step failed, as NOOS_TEST_DNS_SETUP_FAIL asks; this Mac is left \
         partly set up; run `noos dns remove` again to finish\n",
    );
    assert_eq!(
        std::fs::read_to_string(RESOLVER).ok().as_deref(),
        Some(theirs),
        "{RESOLVER} is back"
    );

    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(
        std::fs::read_to_string(RESOLVER).ok().as_deref(),
        Some(theirs),
        "{RESOLVER} is as it was"
    );
    assert_eq!(Snapshot::take(), before, "the Mac is as it was");
}

/// A listener of root's on every address, at `port`, as a system service's would be, which keeps
/// the user's programs from listening on any one address at that port. It writes what it is sent
/// to a file. Dropping it stops it.
struct RootListener {
    dir: TempDir,
    pid: String,
    sudo: std::process::Child,
}

impl RootListener {
    fn on(port: u16) -> Self {
        let dir = tempfile::tempdir().expect("a folder for the listener");
        let (pid, got) = (dir.path().join("pid"), dir.path().join("got"));
        let script = format!(
            "echo $$ > '{}'; exec nc -4 -k -l {port} > '{}'",
            pid.display(),
            got.display()
        );
        let sudo = Command::new("sudo")
            .args(["-n", "sh", "-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("run nc as root");
        let deadline = Instant::now() + WAIT;
        while TcpStream::connect_timeout(&at(Ipv4Addr::LOCALHOST, port), ATTEMPT).is_err() {
            assert!(Instant::now() < deadline, "root's nc listens at {port}");
            thread::sleep(Duration::from_millis(100));
        }
        let pid = std::fs::read_to_string(&pid)
            .expect("nc's process")
            .trim()
            .to_owned();
        Self { dir, pid, sudo }
    }

    /// What it was sent.
    fn got(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("got")).unwrap_or_default()
    }
}

impl Drop for RootListener {
    fn drop(&mut self) {
        sudo(&["kill", &self.pid]);
        let _ = self.sudo.wait();
    }
}

/// While a program of root's listens on every address at 40000, the first port the setup would
/// send the connections to, the setup sends them to another port, one nothing listens on: they
/// reach the service, at any port, and that program is sent nothing.
#[test]
fn setup_sends_the_ports_where_no_other_program_listens() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let theirs = RootListener::on(40_000);
    let net = Network::start();
    let server = Http::serve("not root's");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    for port in [server.port].into_iter().chain(other_ports()) {
        until_curl(&format!("http://next.reno.noos:{port}/"), "not root's");
    }
    assert_eq!(theirs.got(), "", "root's listener was sent nothing");
}

/// A removal that can't read the firewall's rules fails, saying what is left and what to run,
/// and keeps what it needs to finish: run again, it does, and the Mac is as it was.
#[test]
fn remove_that_cannot_read_the_firewall_can_run_again() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let mut net = Network::start();
    let server = Http::serve("read again");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    until_curl("http://next.reno.noos/", "read again");

    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "pf-show");
    net.this.fails(
        &["dns", "remove"],
        "noos: the pf-show step failed, as NOOS_TEST_DNS_SETUP_FAIL asks; this Mac is left \
         partly set up; run `noos dns remove` again to finish\n",
    );
    assert!(
        !pf_rules(ANCHOR).is_empty(),
        "the rules for the ports are still there"
    );
    assert!(
        Path::new(STATE_DIR).join("dns-setup.state").exists(),
        "what the removal needs to finish is kept"
    );

    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(net.this.dns(), "off\n");
    assert!(
        pf_rules(ANCHOR).is_empty(),
        "the rules for the ports are gone"
    );
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

/// A removal that can't keep the note that it has DNS left to turn off, as on a full disk, fails
/// before it changes anything: the Mac stays set up and `noos dns` on. Run again once it can, it
/// undoes the setup and turns `noos dns` off.
#[test]
fn remove_that_cannot_keep_its_note_changes_nothing_and_runs_again() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let server = Http::serve("noted");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    let expected = listing(&net.this.server(), &[("next", FIRST, server.port, true)]);
    net.this.until_dns(&expected);
    let set_up = Snapshot::take();
    // A folder where the note goes keeps it from being written.
    let note = net.this.noos_home().join("dns-remove-pending");
    std::fs::create_dir_all(note.join("in the way")).expect("put a folder where the note goes");

    let output = net.this.output(&["dns", "remove"]);
    assert_eq!(output.status.code(), Some(1), "`noos dns remove` exit code");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    assert_eq!(net.this.dns(), expected, "`noos dns` is still on");
    assert_eq!(Snapshot::take(), set_up, "the Mac is still set up");

    std::fs::remove_dir_all(&note).expect("take the folder away");
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(net.this.dns(), "off\n");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

/// `noos dns remove` refused by `sudo` leaves a node's data directory as it was: one that isn't
/// there, as for a Mac set up by another account or with another `NOOS_HOME`, isn't made, nor
/// any folder above it; and a note a removal left there before is kept, as it was.
#[test]
fn remove_refused_leaves_the_data_directory_as_it_was() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let server = Http::serve("set up by another");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.setup();
    let expected = listing(&net.this.server(), &[("next", FIRST, server.port, true)]);
    net.this.until_dns(&expected);
    let set_up = Snapshot::take();

    for refusal in [Refusal::WrongPassword, Refusal::Cancelled] {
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
            "{refusal:?}: the Mac is still set up"
        );
    }

    for refusal in [Refusal::WrongPassword, Refusal::Cancelled] {
        let mut noted = Node::new();
        std::fs::create_dir_all(noted.noos_home()).expect("a data directory");
        let note = noted.noos_home().join("dns-remove-pending");
        std::fs::write(&note, "left before\n").expect("write the note");
        let sudo = SudoStub::new(refusal);
        sudo.put_on(&mut noted);

        noted.fails(&["dns", "remove"], &needs_rights("remove"));

        assert!(sudo.ran(), "{refusal:?}: `noos dns remove` asked sudo");
        assert_eq!(
            std::fs::read_to_string(&note).ok().as_deref(),
            Some("left before\n"),
            "{refusal:?}: the note is as it was"
        );
        assert_eq!(
            Snapshot::take(),
            set_up,
            "{refusal:?}: the Mac is still set up"
        );
    }
    assert_eq!(net.this.dns(), expected, "`noos dns` is still on");
}

/// Makes the machine work take this for the boot it runs in, rather than what `sysctl
/// kern.bootsessionuuid` shows, so a test can act as if the Mac had restarted.
const TEST_BOOT: &str = "NOOS_TEST_DNS_SETUP_BOOT";

/// Whether this Mac may have its firewall's main ruleset emptied and loaded again, which can
/// lose rules a system service added to it while the test runs: only a runner thrown away after
/// its job, GitHub's own (`RUNNER_ENVIRONMENT=github-hosted`), or one a person marks so with
/// `NOOS_TEST_DISPOSABLE_MAC=1`.
fn is_disposable() -> bool {
    std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted")
        || std::env::var("NOOS_TEST_DISPOSABLE_MAC").as_deref() == Ok("1")
}

/// The pf enable reference the setup holds, from what it keeps to undo itself.
fn setup_token() -> String {
    let state = Path::new(STATE_DIR).join("dns-setup.state");
    sudo(&["cat", &state.to_string_lossy()])
        .1
        .lines()
        .find_map(|line| line.strip_prefix("token "))
        .map(str::to_owned)
        .expect("the setup keeps its pf enable reference")
}

/// Wait up to 10 seconds for the launchd job to have run to its end, with exit code 0, since it
/// was last loaded, as loading it runs it.
#[track_caller]
fn until_job_ran() {
    let deadline = Instant::now() + WAIT;
    loop {
        let shown = job().unwrap_or_default();
        let lines: Vec<&str> = shown.lines().map(str::trim).collect();
        if lines.contains(&"state = not running") && lines.contains(&"last exit code = 0") {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the job {LABEL} ran to its end:\n{shown}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// The firewall's main ruleset, emptied as on a Mac where nothing loaded `/etc/pf.conf`, and put
/// back when dropped as the rules it had, as `pfctl -s` showed them.
struct EmptyMainRules {
    rules: String,
}

impl EmptyMainRules {
    fn take() -> Self {
        let mut rules = String::new();
        for kind in ["nat", "rules"] {
            for line in sudo(&["pfctl", "-s", kind]).1.lines() {
                rules.push_str(line);
                rules.push('\n');
            }
        }
        assert!(
            sudo(&["pfctl", "-f", "/dev/null"]).0,
            "empty the main ruleset"
        );
        assert!(pf_rules("").is_empty(), "the main ruleset is empty");
        Self { rules }
    }
}

impl Drop for EmptyMainRules {
    fn drop(&mut self) {
        let file = tempfile::NamedTempFile::new().expect("a file for the rules");
        std::fs::write(file.path(), &self.rules).expect("write the rules");
        sudo(&["pfctl", "-f", &file.path().to_string_lossy()]);
    }
}

/// The main ruleset the setup loaded from `/etc/pf.conf`, when it had none, is the setup's only
/// in the boot it loaded it in. After a restart, macOS loads the same rules itself, and `noos dns
/// remove`, run before the job at boot does, keeps them. Whether a setup or the job after a
/// restart lets go of the rules of the boot before is the unit tests' of `State`, which need no
/// Mac.
///
/// It empties the main ruleset for a while, so it runs only on a Mac that is thrown away after
/// it: see [`is_disposable`].
#[test]
fn remove_after_a_restart_keeps_the_main_rules_macos_loaded() {
    let Some(machine) = Machine::take() else {
        return;
    };
    if !is_disposable() {
        eprintln!(
            "skipped: this test empties the firewall's main ruleset, which only a Mac thrown \
             away after it may have done: set NOOS_TEST_DISPOSABLE_MAC=1 on one"
        );
        return;
    }
    let empty = EmptyMainRules::take();
    let mut net = Network::start();
    let server = Http::serve("across a restart");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    // The setup, in this boot, and the job that loading it runs, which acts in this boot too and
    // holds the setup's pf enable reference once it's done.
    net.this.setup();
    until_job_ran();
    until_curl("http://next.reno.noos/", "across a restart");
    let loaded = pf_rules("");
    assert!(!loaded.is_empty(), "the setup loaded {}", "/etc/pf.conf");

    // The restart: the setup's reference goes with the boot before, and macOS loads
    // `/etc/pf.conf` itself, the same rules the setup loaded.
    assert!(sudo(&["pfctl", "-X", &setup_token()]).0);
    assert!(sudo(&["pfctl", "-f", "/etc/pf.conf"]).0);
    assert_eq!(pf_rules(""), loaded, "macOS loaded the same rules");
    net.this.env(TEST_BOOT, "after-the-restart");

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(pf_rules(""), loaded, "the main rules macOS loaded are kept");
    assert_eq!(net.this.dns(), "off\n");
    drop(empty);
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

/// With a restrictive umask, which `sudo` passes on to the machine work, `noos dns setup` on a
/// fresh Mac still lets the node read the port the rules send the connections to: `curl` reaches
/// the service by name at any port.
#[test]
fn setup_with_a_restrictive_umask_reaches_a_service_at_any_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    // A fresh Mac has no such folder; one an earlier test left empty goes.
    sudo(&["rmdir", STATE_DIR]);
    assert!(
        !Path::new(STATE_DIR).exists(),
        "a fresh Mac has no {STATE_DIR}"
    );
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

/// With a service `next` exposed at `tcp:127.0.0.1:3000` on a member, after `noos dns setup`,
/// `curl` reaches it at `http://next.reno.noos/`, at `http://next.reno.noos:3000/` and at any
/// other port, and `dscacheutil` gives `next.reno.noos` the address `noos dns` lists for it.
#[test]
fn setup_reaches_next_exposed_at_3000_by_name_at_any_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let server = Http::serve_on(3000, "next at 3000");
    net.member.quiet(&["expose", "next", "tcp:127.0.0.1:3000"]);

    net.this.setup();

    net.this
        .until_dns(&listing(&net.this.server(), &[("next", FIRST, 3000, true)]));
    until_looked_up("next.reno.noos", FIRST);
    until_curl("http://next.reno.noos/", "next at 3000");
    until_curl("http://next.reno.noos:3000/", "next at 3000");
    for port in other_ports() {
        until_curl(&format!("http://next.reno.noos:{port}/"), "next at 3000");
    }
    drop(server);
}

/// A DNS server on `127.0.0.1` at a port of its own, which the system sends the lookups of names
/// ending in `.<domain>` to through `/etc/resolver/<domain>`, and which gives every name `address`,
/// for no time, so nothing keeps its answer. It counts the lookups it answers. Dropping it stops it
/// and takes its resolver away.
struct DnsServer {
    domain: String,
    /// Its resolver, `/etc/resolver/<domain>`, which this made, and the file it made there.
    resolver: PathBuf,
    made: Option<u64>,
    asked: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl DnsServer {
    /// Serve a domain of its own, which ends in `noos` but not in `.noos`, and which no resolver
    /// of the Mac has: its resolver is made only where nothing is, not even a link, so the test
    /// never changes, nor takes away, a resolver that was there.
    fn serve(address: Ipv4Addr) -> Self {
        static SERVED: AtomicUsize = AtomicUsize::new(0);
        let domain = format!(
            "test{}-{}xnoos",
            std::process::id(),
            SERVED.fetch_add(1, Ordering::SeqCst)
        );
        let resolver = PathBuf::from(format!("/etc/resolver/{domain}"));
        match std::fs::symlink_metadata(&resolver) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            _ => panic!(
                "{} is there already: the test won't touch it",
                resolver.display()
            ),
        }
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, free_port())).expect("a DNS socket");
        let port = socket.local_addr().expect("its address").port();
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .expect("a socket that can be stopped");
        let (asked, stop) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let (counting, stopping) = (Arc::clone(&asked), Arc::clone(&stop));
        let thread = thread::spawn(move || {
            let mut buf = [0; 512];
            while !stopping.load(Ordering::SeqCst) {
                let Ok((len, from)) = socket.recv_from(&mut buf) else {
                    continue;
                };
                if let Some(reply) = dns_reply(&buf[..len], address) {
                    counting.fetch_add(1, Ordering::SeqCst);
                    let _ = socket.send_to(&reply, from);
                }
            }
        });
        let mut server = Self {
            domain,
            resolver,
            made: None,
            asked,
            stop,
            thread: Some(thread),
        };
        assert!(sudo(&["mkdir", "-p", "/etc/resolver"]).0);
        // `set -C` makes the shell create the file only where nothing is, links included.
        let path = server.resolver.to_string_lossy().into_owned();
        assert!(
            sudo(&[
                "/bin/sh",
                "-c",
                "set -C && printf 'nameserver 127.0.0.1\\nport %s\\n' \"$2\" > \"$1\"",
                "sh",
                &path,
                &port.to_string(),
            ])
            .0,
            "make {path}"
        );
        let made = std::fs::symlink_metadata(&server.resolver).expect("the resolver it made");
        assert!(made.is_file(), "{path} is a file");
        server.made = Some(std::os::unix::fs::MetadataExt::ino(&made));
        server
    }

    /// How many lookups it answered.
    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Drop for DnsServer {
    fn drop(&mut self) {
        // Only the file it made goes, and only while it is still that file.
        if let Some(made) = self.made
            && std::fs::symlink_metadata(&self.resolver).is_ok_and(|there| {
                there.is_file() && std::os::unix::fs::MetadataExt::ino(&there) == made
            })
        {
            sudo(&["rm", "-f", &self.resolver.to_string_lossy()]);
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The answer to the DNS query `query`: `address` for a query of type A, and no address for any
/// other, or `None` when it isn't a query of one question.
fn dns_reply(query: &[u8], address: Ipv4Addr) -> Option<Vec<u8>> {
    if query.len() < 12 || query[4..6] != [0, 1] {
        return None;
    }
    let mut end = 12;
    loop {
        let len = usize::from(*query.get(end)?);
        end += 1 + len;
        if len == 0 {
            break;
        }
    }
    let question = query.get(12..end + 4)?;
    let is_a = question[question.len() - 4..question.len() - 2] == [0, 1];
    let mut reply = Vec::new();
    reply.extend_from_slice(&query[..2]);
    reply.extend_from_slice(&[0x81, 0x80, 0, 1, 0, u8::from(is_a), 0, 0, 0, 0]);
    reply.extend_from_slice(question);
    if is_a {
        reply.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4]);
        reply.extend_from_slice(&address.octets());
    }
    Some(reply)
}

/// Empty the system's DNS cache, so the next lookup is asked again.
fn flush_dns_cache() {
    sudo(&["dscacheutil", "-flushcache"]);
    sudo(&["killall", "-HUP", "mDNSResponder"]);
}

/// Wait up to 10 seconds for a lookup of `name`, made afresh, to be answered by `server` with
/// exactly `address`.
#[track_caller]
fn until_looked_up_afresh(name: &str, server: &DnsServer, address: Ipv4Addr) {
    let expected = vec![address.to_string()];
    let deadline = Instant::now() + WAIT;
    loop {
        flush_dns_cache();
        let asked = server.asked();
        let found = looked_up(name);
        if found == expected && server.asked() > asked {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`dscacheutil -q host -a name {name}` shows {found:?}, not {expected:?} from its \
             own resolver"
        );
        thread::sleep(Duration::from_millis(200));
    }
}

/// A name that doesn't end in `.noos`, even one that ends in `noos`, is looked up as before
/// `noos dns setup`: by the resolver the system has for it, asked afresh.
#[test]
fn names_not_ending_in_noos_resolve_as_before() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let address = Ipv4Addr::new(127, 0, 0, 42);
    let theirs = DnsServer::serve(address);
    let name = format!("web.{}", theirs.domain);
    until_looked_up_afresh(&name, &theirs, address);
    let net = Network::start();
    let server = Http::serve("next");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    until_curl("http://next.reno.noos/", "next");
    until_looked_up_afresh(&name, &theirs, address);
}

// --- Rules of other programs in the setup's anchor ----------------------------------------------

/// A rule another program loaded into [`ANCHOR`], which the setup's rules go in.
const THEIR_RULE: &str =
    "rdr pass on lo0 inet proto tcp from any to 127.78.0.1 port 9 -> 127.0.0.1 port 9\n";

/// Rules another program loaded into [`ANCHOR`], taken away again when dropped.
struct TheirRules {
    /// The anchor's rules once they were loaded, as [`pf_rules`] shows them.
    shown: Vec<String>,
}

impl TheirRules {
    fn load() -> Self {
        let mut pfctl = Command::new("sudo")
            .args(["-n", "pfctl", "-a", ANCHOR, "-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("run pfctl");
        pfctl
            .stdin
            .take()
            .expect("a piped stdin")
            .write_all(THEIR_RULE.as_bytes())
            .expect("send pfctl the rule");
        assert!(
            pfctl.wait().expect("wait for pfctl").success(),
            "load their rule"
        );
        let shown = pf_rules(ANCHOR);
        assert!(!shown.is_empty(), "{ANCHOR} has their rule");
        Self { shown }
    }
}

impl Drop for TheirRules {
    fn drop(&mut self) {
        sudo(&["pfctl", "-a", ANCHOR, "-F", "all"]);
    }
}

/// When the anchor the setup's rules go in has rules another program loaded, `noos dns setup`
/// fails, saying so, and changes nothing: their rules stay, and the Mac isn't set up. `noos dns
/// remove` then changes nothing either.
#[test]
fn setup_refuses_an_anchor_with_rules_it_did_not_load() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let theirs = TheirRules::load();
    let before = Snapshot::take();

    net.this.fails(
        &["dns", "setup"],
        &format!(
            "noos: the pf anchor {ANCHOR} has rules noos dns setup didn't load, which it won't \
             replace\n"
        ),
    );

    assert_eq!(net.this.dns(), "off\n");
    assert!(!is_set_up(), "nothing of the setup is there");
    assert_eq!(
        pf_rules(ANCHOR),
        theirs.shown,
        "their rules are as they were"
    );
    assert_eq!(Snapshot::take(), before, "the Mac is as it was");
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(
        pf_rules(ANCHOR),
        theirs.shown,
        "their rules are as they were"
    );
    assert_eq!(Snapshot::take(), before, "the Mac is as it was");
}

/// A setup that failed before it loaded any rules owns none: when another program then loads
/// rules into the anchor, `noos dns remove` undoes the setup and leaves them as they are.
#[test]
fn remove_after_an_early_failure_keeps_rules_another_program_loaded() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let mut net = Network::start();
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "resolver");
    net.this.fails(
        &["dns", "setup"],
        "noos: the resolver step failed, as NOOS_TEST_DNS_SETUP_FAIL asks; this Mac is left \
         partly set up; run `noos dns remove` to undo it\n",
    );
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    let theirs = TheirRules::load();

    net.this.quiet(&["dns", "remove"]);

    assert_eq!(
        pf_rules(ANCHOR),
        theirs.shown,
        "their rules are as they were"
    );
    assert!(!is_set_up(), "the setup is undone");
}

// --- Other connections while the setup checks its port -----------------------------------------

/// Clients of another program that connect, again and again, to the ports the setup may pick, on
/// `127.0.0.1` and on the last setup address, and to a port of that address the rules send on,
/// and send bytes without end on every connection they get, until dropped.
struct Flood {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Flood {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let senders = Arc::new(AtomicUsize::new(0));
            let mut targets = vec![SocketAddr::from((LAST, 9))];
            for port in 40_000..40_010 {
                targets.push(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
                targets.push(SocketAddr::from((LAST, port)));
            }
            while !stopping.load(Ordering::SeqCst) {
                for target in &targets {
                    if senders.load(Ordering::SeqCst) >= 32 {
                        break;
                    }
                    let Ok(mut stream) =
                        TcpStream::connect_timeout(target, Duration::from_millis(50))
                    else {
                        continue;
                    };
                    senders.fetch_add(1, Ordering::SeqCst);
                    let (sending, stop) = (Arc::clone(&senders), Arc::clone(&stopping));
                    thread::spawn(move || {
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                        let bytes = [b'x'; 4096];
                        while !stop.load(Ordering::SeqCst) {
                            match stream.write(&bytes) {
                                Ok(_) => {}
                                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                                Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
                                Err(_) => break,
                            }
                        }
                        sending.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                thread::sleep(Duration::from_millis(5));
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Flood {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Run `noos dns setup` for `node` while [`Flood`] sends to the ports the setup may pick, and
/// return its output, or fail the test when it doesn't end within 90 seconds.
fn setup_while_flooded(node: &Node) -> Output {
    let flood = Flood::start();
    let mut child = node
        .command(&["dns", "setup"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run noos dns setup");
    let deadline = Instant::now() + Duration::from_secs(90);
    while child.try_wait().expect("wait for noos dns setup").is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            drop(flood);
            panic!("`noos dns setup` didn't end while another program sent to its port");
        }
        thread::sleep(Duration::from_millis(100));
    }
    drop(flood);
    child.wait_with_output().expect("noos dns setup's output")
}

/// While another program connects, again and again, to the ports the setup may pick and sends
/// without end, `noos dns setup` still ends in time and sets the Mac up: a service is reached by
/// name at any port.
#[test]
fn setup_ends_while_another_program_sends_to_its_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let server = Http::serve("checked");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    let output = setup_while_flooded(&net.this);

    assert!(
        output.status.success(),
        "`noos dns setup` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for port in [server.port].into_iter().chain(other_ports()) {
        until_curl(&format!("http://next.reno.noos:{port}/"), "checked");
    }
}

/// The setup's check of its rules takes only its own connection: when the rules don't send the
/// ports where they should, as `NOOS_TEST_DNS_SETUP_FAIL=redirect` makes them, the setup fails
/// with the check's error, in time, however many connections another program makes to the ports
/// the setup may pick.
#[test]
fn setup_with_a_broken_redirect_fails_whatever_other_programs_send() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let mut net = Network::start();
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "redirect");

    let output = setup_while_flooded(&net.this);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "`noos dns setup` failed: {stderr}"
    );
    assert!(
        stderr.starts_with(&format!(
            "noos: a connection to {LAST}:9 doesn't reach {LAST}:"
        )) && stderr
            .ends_with("; this Mac is left partly set up; run `noos dns remove` to undo it\n"),
        "`noos dns setup` said: {stderr}"
    );
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    net.this.quiet(&["dns", "remove"]);
}
