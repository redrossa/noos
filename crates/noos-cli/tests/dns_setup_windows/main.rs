//! `noos dns setup` and `noos dns remove` on Windows: the device set up to reach the network's
//! services by name, in any program, and set back.
//!
//! On Windows the node answers DNS queries on `127.0.0.1:53` without `NOOS_DNS_ADDRESS`, since
//! Windows sends lookups to port 53 only. `noos dns setup`, from an elevated shell, adds a rule to
//! the Name Resolution Policy Table (NRPT), the table of rules Windows' DNS client follows before
//! anything else, which sends every lookup of a name ending in `.noos` to `127.0.0.1`, and turns
//! `noos dns` on. `Get-DnsClientNrptRule` shows the rule, which Windows keeps, not the node. `noos
//! dns remove` takes it away again and turns `noos dns` off. Windows has every `127.x.x.x` address
//! on its loopback already, so the node listens on each name's own address at the port it was
//! exposed at, and nothing needs redirecting: a service is reached only at its own port.
//!
//! These tests change the device: the setup adds an NRPT rule, and some tests add a local user.
//! So they need an administrator, as CI's Windows runners are, and `127.0.0.1:53` free over UDP
//! and TCP, for the node to answer there. Without them they say so on stderr and check nothing,
//! except on CI (`CI` set, as GitHub Actions sets it), where they fail instead. A device that has
//! an NRPT rule for `.noos` names already, such as a person's own setup, is refused the same way:
//! the tests never take away what they didn't make. What they make, they take away again: only
//! that.
//!
//! They are a test binary of their own, rather than part of `tests/cli`, because what they change
//! is the whole device's: cargo runs one test binary at a time, so the tests there never see a
//! device half set up, and never find `127.0.0.1:53` taken by a node here. Here, each test holds
//! [`Machine`] for as long as it runs, so they run one at a time too, and each one puts the device
//! back as it found it when it ends, whether it passed or not.
//!
//! Every node is the `noos` binary's, in a data directory of its own, in local network mode. The
//! node a test sets up answers DNS queries where a node does by default, `127.0.0.1:53`; its
//! members answer on `127.0.0.1` at a port of their own. Lookups are made as programs make them:
//! by `curl.exe`, by .NET's `Dns.GetHostAddresses`, which asks the system's resolver as every
//! program does, and by `Resolve-DnsName`, as a person runs it. The DNS client's cache is cleared
//! before each lookup, so each one is asked afresh.
//!
//! The servers behind the names ([`Http`]) are HTTP servers on `127.0.0.1` that answer every
//! request with their label.
//!
//! A shell that isn't elevated is a standard local user's, made for the test ([`StandardUser`]),
//! which runs `noos` through a scheduled task of its own: CI's runners are administrators, and a
//! process can't take its own rights away.
//!
//! Choices the issue leaves open, made here:
//!
//! - `noos dns setup` starts the node when none is running, as `noos dns on` does, and as on Linux
//!   and macOS; `noos dns remove`, on a device that is set up, starts it to turn `noos dns` off, as
//!   there. Either way the node runs as the user, not as an administrator: the Administrators
//!   group is no group it acts as, even when the shell that ran the command was elevated;
//! - the port the node answers on is the running node's, or, with none running, the one a node
//!   started now would answer on, as on Linux and macOS: a node answering on another port fails
//!   `noos dns setup` even when `NOOS_DNS_ADDRESS` is unset for the command itself;
//! - run from a shell that isn't elevated, both commands fail with `needs administrator rights`
//!   before anything else: before the port is checked, and also `noos dns remove` on a device
//!   that isn't set up;
//! - from an elevated shell, `noos dns remove` on a device that isn't set up does nothing at all:
//!   it starts no node, and leaves `noos dns` on when `noos dns on` turned it on, as on Linux and
//!   macOS;
//! - `http://next.reno.noos/` not reaching a service exposed at port 3000 means a refused
//!   connection at port 80: `curl.exe` exits 7, as it does when it can't connect;
//! - the NRPT rule's namespace is `.noos` alone, and its name servers `127.0.0.1` alone; every
//!   other rule stays as it was, and so do the names in `%ProgramData%` and `%ProgramFiles%`
//!   after the removal.

#![cfg(windows)]

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU16, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use noos_node::{Client, Config};
use noos_sys::testing::elevated;
use tempfile::TempDir;

/// How long a test waits for something to happen after the command that causes it, and for bytes
/// to arrive.
const WAIT: Duration = Duration::from_secs(10);

/// How long a test waits for a command it runs as a [`StandardUser`] to end: the scheduled task's
/// logon included.
const AS_USER: Duration = Duration::from_secs(60);

/// The first address `noos dns` gives a name.
const FIRST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

/// Where the node a test sets up answers DNS queries, as `noos dns` shows it: a node's default on
/// Windows.
const SERVER: &str = "127.0.0.1:53";

/// The NRPT rule `noos dns setup` adds, as [`NrptRule::shown`] shows it: every name ending in
/// `.noos` sent to `127.0.0.1`.
const NOOS_RULE: &str = ".noos -> 127.0.0.1";

/// The message of `noos dns <action>` run from a shell that isn't elevated.
fn needs_rights(action: &str) -> String {
    format!("noos: noos dns {action} needs administrator rights\n")
}

/// The message of `noos dns setup` when the node answers on a port other than 53.
const NOT_PORT_53: &str =
    "noos: Windows sends lookups only to port 53; unset NOOS_DNS_ADDRESS or give it port 53\n";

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

/// Run `program` with `args`, and insist it worked.
#[track_caller]
fn run_ok(program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|err| panic!("run {program}: {err}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Run `script` in Windows PowerShell, and return whether it exited 0 and its stdout. The scripts
/// here quote with `'` alone, which the command line passes on as it is.
fn powershell(script: &str) -> (bool, String) {
    run(
        "powershell.exe",
        &[
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ],
    )
}

/// The lines `script` prints in Windows PowerShell, which must work.
#[track_caller]
fn powershell_lines(script: &str) -> Vec<String> {
    let (ok, out) = powershell(&format!("$ErrorActionPreference = 'Stop'; {script}"));
    assert!(ok, "PowerShell failed to run: {script}\n{out}");
    out.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// One rule of the NRPT, as `Get-DnsClientNrptRule` shows it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct NrptRule {
    /// The rule's name, a GUID Windows gives it.
    name: String,
    /// The names it covers, its `Namespace`, joined by `,`.
    namespace: String,
    /// Where it sends their lookups, its `NameServers`, joined by `,`.
    name_servers: String,
    /// Its `DisplayName` and `Comment`, joined by `|`.
    rest: String,
}

impl NrptRule {
    /// What the rule does: `<namespace> -> <name servers>`.
    fn shown(&self) -> String {
        format!("{} -> {}", self.namespace, self.name_servers)
    }

    /// Whether it covers any name of noos's: a namespace with `noos` in it.
    fn is_noos(&self) -> bool {
        self.namespace.to_ascii_lowercase().contains("noos")
    }
}

/// Every rule of the NRPT, as `Get-DnsClientNrptRule` shows them.
fn nrpt_rules() -> BTreeSet<NrptRule> {
    powershell_lines(
        "Get-DnsClientNrptRule | ForEach-Object { '{0}|{1}|{2}|{3}|{4}' -f $_.Name, \
         (@($_.Namespace) -join ','), (@($_.NameServers) -join ','), $_.DisplayName, $_.Comment }",
    )
    .into_iter()
    .map(|line| {
        let mut parts = line.splitn(4, '|');
        let mut next = || parts.next().unwrap_or_default().to_owned();
        NrptRule {
            name: next(),
            namespace: next(),
            name_servers: next(),
            rest: next(),
        }
    })
    .collect()
}

/// What the rules of the NRPT that cover a name of noos's do, as [`NrptRule::shown`] shows them.
fn noos_rules() -> Vec<String> {
    nrpt_rules()
        .iter()
        .filter(|rule| rule.is_noos())
        .map(NrptRule::shown)
        .collect()
}

/// Clear the DNS client's cache, so the next lookup is asked afresh.
fn clear_dns_cache() {
    powershell("Clear-DnsClientCache");
}

/// The IPv4 addresses `Resolve-DnsName <name>` shows, asked afresh, or `None` when it fails.
fn resolve_dns_name(name: &str) -> Option<Vec<Ipv4Addr>> {
    let (ok, shown) = powershell(&format!(
        "$ErrorActionPreference = 'Stop'; Clear-DnsClientCache; Resolve-DnsName {name} | \
         Where-Object {{ $_.Section -eq 'Answer' -and $_.Type -eq 'A' }} | \
         ForEach-Object {{ $_.IPAddress }}"
    ));
    ok.then(|| {
        shown
            .split_whitespace()
            .filter_map(|word| word.parse().ok())
            .collect()
    })
}

/// Wait up to 10 seconds for `Resolve-DnsName <name>` to show exactly `address`.
#[track_caller]
fn until_resolved(name: &str, address: Ipv4Addr) {
    let deadline = Instant::now() + WAIT;
    loop {
        let found = resolve_dns_name(name);
        if found.as_deref() == Some(&[address][..]) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`Resolve-DnsName {name}` shows {found:?}, not {address}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// The addresses programs get for `name`, as .NET's `Dns.GetHostAddresses` gives them, asked
/// afresh, sorted. Empty when it fails.
fn host_addresses(name: &str) -> Vec<String> {
    let (_, shown) = powershell(&format!(
        "Clear-DnsClientCache; [System.Net.Dns]::GetHostAddresses('{name}') | \
         ForEach-Object {{ $_.IPAddressToString }}"
    ));
    let mut found: Vec<String> = shown.split_whitespace().map(str::to_owned).collect();
    found.sort();
    found.dedup();
    found
}

/// What `curl.exe <url>` printed, and its exit code, within a few seconds.
fn curl(url: &str) -> (Option<i32>, String) {
    let output = Command::new("curl.exe")
        .args(["-sS", "--noproxy", "*", "--max-time", "5", url])
        .stdin(Stdio::null())
        .output()
        .expect("run curl.exe");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// Wait up to 10 seconds for `curl.exe <url>` to print `label`, what the server behind it says.
#[track_caller]
fn until_curl(url: &str, label: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        clear_dns_cache();
        let (code, got) = curl(url);
        if code == Some(0) && got == label {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`curl.exe {url}` exited {code:?} printing {got:?}, not {label:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// `address` at `port`.
fn at(address: Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr::from((address, port))
}

/// Expect a connection to `addr` to be refused: nothing listens there.
#[track_caller]
fn refused(addr: SocketAddr) {
    match TcpStream::connect_timeout(&addr, WAIT) {
        Ok(_) => panic!("a connection to {addr} is made"),
        Err(err) => assert_eq!(
            err.kind(),
            ErrorKind::ConnectionRefused,
            "a connection to {addr} is refused: {err}"
        ),
    }
}

/// Whether `127.0.0.1:53` is free over both UDP and TCP right now, for the node to answer there.
fn port_53_is_free() -> bool {
    let server = at(Ipv4Addr::LOCALHOST, 53);
    UdpSocket::bind(server).is_ok() && TcpListener::bind(server).is_ok()
}

/// A short random suffix, so names a test creates on the machine can't clash.
fn suffix() -> String {
    let dir = tempfile::tempdir().expect("a temp dir to name things after");
    let name = dir.path().file_name().expect("a temp dir has a name");
    let mut hex = String::new();
    for byte in name.as_encoded_bytes() {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.chars().rev().take(8).collect()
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

        let missing = if !elevated() {
            Some("an administrator")
        } else if !port_53_is_free() {
            Some("127.0.0.1:53 free over UDP and TCP")
        } else {
            None
        };
        if let Some(missing) = missing {
            assert!(
                !on_ci(),
                "CI's Windows runners need {missing}, which these tests need"
            );
            eprintln!("skipped: these tests change the device, and need {missing}");
            return None;
        }
        if !noos_rules().is_empty() {
            assert!(
                !on_ci(),
                "this device has an NRPT rule for noos's names already, which these tests would \
                 take away: they refuse to run on it"
            );
            eprintln!(
                "skipped: this device has an NRPT rule for noos's names already, which these \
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

/// The folders whose names, one level down, the setup may add to and the removal puts back: where
/// a program, or what the setup keeps, would go.
fn folders() -> Vec<PathBuf> {
    ["ProgramData", "ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect()
}

/// The names in `folder` with `noos` in them, in any letter case.
fn noos_names(folder: &Path) -> BTreeSet<String> {
    std::fs::read_dir(folder)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.to_ascii_lowercase().contains("noos"))
                .collect()
        })
        .unwrap_or_default()
}

/// What the tests check is kept, or put back, on the device.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    /// Every rule of the NRPT.
    rules: BTreeSet<NrptRule>,
    /// The names with `noos` in them in each of [`folders`].
    folders: BTreeMap<PathBuf, BTreeSet<String>>,
}

impl Snapshot {
    fn take() -> Self {
        Self {
            rules: nrpt_rules(),
            folders: folders()
                .into_iter()
                .map(|folder| {
                    let names = noos_names(&folder);
                    (folder, names)
                })
                .collect(),
        }
    }

    /// Expect `self`, taken after `noos dns setup`, to have every NRPT rule `before` had, as it
    /// was, and one more: [`NOOS_RULE`].
    #[track_caller]
    fn added_the_rule_to(&self, before: &Snapshot) {
        let gone: Vec<&NrptRule> = before.rules.difference(&self.rules).collect();
        assert!(
            gone.is_empty(),
            "every other NRPT rule is as it was: {gone:?} changed"
        );
        let added: Vec<String> = self
            .rules
            .difference(&before.rules)
            .map(NrptRule::shown)
            .collect();
        assert_eq!(
            added,
            [NOOS_RULE],
            "`noos dns setup` added one NRPT rule, for `.noos` names"
        );
    }
}

/// Take away what the test made that is left on the device, and nothing `before` had: NRPT rules
/// for noos's names, and names with `noos` in them in [`folders`]; then clear the DNS client's
/// cache.
fn clean(before: &Snapshot) {
    for rule in nrpt_rules() {
        if rule.is_noos() && !before.rules.contains(&rule) {
            powershell(&format!(
                "Remove-DnsClientNrptRule -Name '{}' -Force",
                rule.name
            ));
        }
    }
    for folder in folders() {
        let had = before.folders.get(&folder).cloned().unwrap_or_default();
        for name in noos_names(&folder) {
            if !had.contains(&name) {
                let path = folder.join(&name);
                let _ = std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path));
            }
        }
    }
    clear_dns_cache();
}

// --- Nodes and servers ------------------------------------------------------------------------

/// A port nothing listens on on `127.0.0.1`, over TCP and UDP, from 20000-31999, out of the range
/// the system gives port-0 sockets. Each call takes the next one.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    const FIRST_PORT: u16 = 20_000;
    const COUNT: u16 = 12_000;

    let start = std::process::id() as u16 % COUNT;
    loop {
        let port = FIRST_PORT + (start + NEXT.fetch_add(1, Ordering::SeqCst) % COUNT) % COUNT;
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
            && UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
        {
            return port;
        }
    }
}

/// Run `future` to its end on a runtime of its own.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(future)
}

/// A node, the `noos` binary's, in a data directory of its own and local network mode. Dropping
/// it stops it.
struct Node {
    home: TempDir,
    envs: Vec<(String, String)>,
}

impl Node {
    /// A node, not started, answering DNS queries where a node does by default: [`SERVER`].
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().expect("a NOOS_HOME"),
            envs: Vec::new(),
        }
    }

    /// A node, not started, answering DNS queries on `127.0.0.1` at a port of its own: a member,
    /// which leaves [`SERVER`] to the node the test sets up.
    fn member() -> Self {
        let mut node = Self::new();
        node.answer_on(free_port());
        node
    }

    /// Have the node answer DNS queries on `127.0.0.1:<port>` from when it next starts.
    fn answer_on(&mut self, port: u16) {
        self.env("NOOS_DNS_ADDRESS", &format!("127.0.0.1:{port}"));
    }

    /// Set a variable for every command, and for the node they start.
    fn env(&mut self, key: &str, value: &str) {
        self.unset(key);
        self.envs.push((key.to_owned(), value.to_owned()));
    }

    /// Set no value of `key` for the commands from now on: the one they inherit is left out too.
    fn unset(&mut self, key: &str) {
        self.envs.retain(|(set, _)| set != key);
    }

    /// `noos <args>` for this node.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_noos"));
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

    /// The config its commands find the node with.
    fn config(&self) -> Config {
        let home = self.noos_home().display().to_string();
        Config::from_vars(|name| (name == "NOOS_HOME").then(|| home.clone()))
            .expect("a config for the node")
    }

    /// Whether its node is running, answering on its socket.
    fn running(&self) -> bool {
        let config = self.config();
        block_on(Client::connect(&config)).is_ok()
    }

    /// Its node's ID, as a command takes it.
    fn id(&self) -> String {
        let config = self.config();
        let deadline = Instant::now() + WAIT;
        loop {
            match block_on(Client::connect(&config)) {
                Ok(client) => return client.node_id().to_string(),
                Err(err) => assert!(Instant::now() < deadline, "no node answers: {err}"),
            }
            thread::sleep(Duration::from_millis(50));
        }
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

    /// Wait up to 10 seconds for the first line of `noos dns` to be `expected`, and return all it
    /// printed.
    #[track_caller]
    fn until_dns_first_line(&self, expected: &str) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            let shown = self.dns();
            if shown.lines().next() == Some(expected) {
                return shown;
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

    /// Start its node as from a shell that isn't elevated, as `runas /trustlevel:0x20000` runs a
    /// program, through `noos --start-as-user <FILE>` with this node's environment, and wait until
    /// it answers. From this elevated test, any command would start it as an administrator, as on
    /// `main`, which `noos dns setup` refuses to reuse.
    fn start_as_user(&self) {
        let mut text = String::new();
        let mut vars: Vec<(String, String)> = std::env::vars()
            .filter(|(key, _)| !key.starts_with("NOOS_") && !key.contains('='))
            .collect();
        vars.push((
            "NOOS_HOME".to_owned(),
            self.noos_home().display().to_string(),
        ));
        vars.push(("NOOS_NETWORK".to_owned(), "local".to_owned()));
        vars.extend(self.envs.iter().cloned());
        for (key, value) in vars {
            text.push_str(&format!("{key}\0{value}\0"));
        }
        let file = self.home.path().join("start-as-user.env");
        std::fs::write(&file, text).expect("write the environment");
        run_ok(
            r"C:\Windows\System32\runas.exe",
            &[
                "/trustlevel:0x20000",
                &format!(
                    "\"{}\" --start-as-user \"{}\"",
                    env!("CARGO_BIN_EXE_noos"),
                    file.display()
                ),
            ],
        );
        let deadline = Instant::now() + 3 * WAIT;
        while !self.running() {
            assert!(
                Instant::now() < deadline,
                "the node started as the user answers"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// `noos dns setup`, which works and prints nothing.
    #[track_caller]
    fn setup(&self) {
        self.quiet(&["dns", "setup"]);
    }

    /// `noos dns remove`, which works and prints nothing.
    #[track_caller]
    fn remove(&self) {
        self.quiet(&["dns", "remove"]);
    }

    /// Stop the node, if one runs, and wait for it to be gone.
    fn stop(&self) {
        let _ = self.output(&["stop"]);
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `noos dns`'s output while on and answering on [`SERVER`], with one line per `(name, address,
/// port, listening)`, in the order given and padded as `noos dns` pads them.
fn listing(lines: &[(&str, Ipv4Addr, u16, bool)]) -> String {
    let width = lines.iter().map(|(name, ..)| name.len()).max().unwrap_or(0) + 2;
    let addresses: Vec<String> = lines
        .iter()
        .map(|(_, address, port, _)| format!("{address}:{port}"))
        .collect();
    let address_width = addresses.iter().map(String::len).max().unwrap_or(0) + 2;
    let mut text = format!("on, answering on {SERVER}\n");
    for ((name, _, _, listening), address) in lines.iter().zip(&addresses) {
        let state = if *listening {
            "listening"
        } else {
            "not listening"
        };
        text.push_str(&format!("{name:width$}{address:address_width$}{state}\n"));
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
    /// The network, with this node running as the user and `noos dns` off on it.
    fn start() -> Self {
        let this = Node::new();
        let member = Node::member();
        this.start_as_user();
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
    /// The server, at `port`, which nothing else may listen on.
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
                        thread::spawn(move || answer_http(stream, label));
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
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

impl Drop for Http {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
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

// --- A shell that isn't elevated --------------------------------------------------------------

/// What a command run as a [`StandardUser`] exited with, printed and said.
#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// A standard local account, made for the test and removed when dropped, that runs `noos` in a
/// folder of its own, `<SystemDrive>\noos-dns-<suffix>`: a copy of the build's `noos.exe`, and its
/// `NOOS_HOME`, `home`, which nothing creates until a node starts.
///
/// Each command runs through a scheduled task of its own, which logs on as the account: a batch
/// file that runs `noos` with its output in files beside it, and writes its exit code last. A task
/// logs on as a batch job, which Windows grants a standard account only through a group that has
/// the right: the account is in Performance Log Users, `S-1-5-32-559`, which has it by default and
/// no administrator's rights.
///
/// Its profile, which the task's logon makes, goes when it is dropped, or, while Windows still has
/// it loaded, when a later one is made once Windows has unloaded it, as after a restart: every
/// profile of an earlier one that isn't loaded.
struct StandardUser {
    name: String,
    password: String,
    dir: PathBuf,
    task: String,
}

impl StandardUser {
    fn create() -> Self {
        let suffix = suffix();
        let name = format!("noosdns{suffix}");
        let password = format!("Nx7!{}a", self::suffix());
        powershell(PROFILES_LEFT);
        run_ok("net", &["user", &name, &password, "/add"]);
        powershell_lines(&format!(
            "Add-LocalGroupMember -SID S-1-5-32-559 -Member '{name}'"
        ));
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
        let dir = PathBuf::from(format!("{drive}\\noos-dns-{suffix}"));
        let user = Self {
            task: format!("noos-dns-test-{suffix}"),
            name,
            password,
            dir,
        };
        std::fs::create_dir(&user.dir).expect("a folder for the standard user");
        run_ok(
            "icacls",
            &[
                &user.dir.display().to_string(),
                "/grant",
                &format!("{}:(OI)(CI)F", user.name),
            ],
        );
        std::fs::copy(env!("CARGO_BIN_EXE_noos"), user.dir.join("noos.exe"))
            .expect("copy noos.exe where the standard user can run it");
        user
    }

    /// The `NOOS_HOME` its commands run with.
    fn noos_home(&self) -> PathBuf {
        self.dir.join("home")
    }

    /// Run `noos <args>` as this user, with its `NOOS_HOME`, `NOOS_NETWORK=local`, no
    /// `NOOS_DNS_ADDRESS` but in `envs`, and `envs`, and wait for it to end.
    fn noos(&self, args: &[&str], envs: &[(&str, &str)]) -> Ran {
        let file = |name: &str| self.dir.join(name).display().to_string();
        for name in ["stdout.txt", "stderr.txt", "code.txt", "code.tmp"] {
            let _ = std::fs::remove_file(self.dir.join(name));
        }
        let mut script = String::from("@echo off\r\n");
        script.push_str(&format!(
            "set \"NOOS_HOME={}\"\r\n",
            self.noos_home().display()
        ));
        script.push_str("set \"NOOS_NETWORK=local\"\r\n");
        script.push_str("set \"NOOS_DNS_ADDRESS=\"\r\n");
        for (key, value) in envs {
            script.push_str(&format!("set \"{key}={value}\"\r\n"));
        }
        script.push_str(&format!(
            "\"{}\" {} > \"{}\" 2> \"{}\"\r\n",
            file("noos.exe"),
            args.join(" "),
            file("stdout.txt"),
            file("stderr.txt"),
        ));
        script.push_str(&format!("> \"{}\" echo %ERRORLEVEL%\r\n", file("code.tmp")));
        script.push_str(&format!(
            "move /y \"{}\" \"{}\" > nul\r\n",
            file("code.tmp"),
            file("code.txt")
        ));
        std::fs::write(self.dir.join("job.cmd"), script).expect("write the job");

        // Allowed to start, and to keep running, on a laptop's battery, which a task by default
        // isn't.
        let computer = std::env::var("COMPUTERNAME").expect("COMPUTERNAME");
        powershell_lines(&format!(
            "$action = New-ScheduledTaskAction -Execute '{job}'; \
             $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries \
             -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes 5); \
             Register-ScheduledTask -TaskName '{task}' -Action $action -Settings $settings \
             -User '{computer}\\{name}' -Password '{password}' -RunLevel Limited -Force | Out-Null; \
             Start-ScheduledTask -TaskName '{task}'",
            job = file("job.cmd"),
            task = self.task,
            name = self.name,
            password = self.password,
        ));

        let code_file = self.dir.join("code.txt");
        let deadline = Instant::now() + AS_USER;
        while !code_file.exists() {
            assert!(
                Instant::now() < deadline,
                "`noos {}` as a standard user didn't end; the task:\n{}",
                args.join(" "),
                powershell(&format!(
                    "Get-ScheduledTaskInfo -TaskName '{}' | Format-List | Out-String -Width 200",
                    self.task
                ))
                .1
            );
            thread::sleep(Duration::from_millis(200));
        }
        let read = |name: &str| {
            std::fs::read(self.dir.join(name))
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default()
        };
        Ran {
            code: read("code.txt").trim().parse().ok(),
            stdout: read("stdout.txt"),
            stderr: read("stderr.txt"),
        }
    }

    /// Run `noos <args>` as this user, and expect it to fail as a shell that isn't elevated does:
    /// exit 1, nothing printed, and exactly `needs administrator rights` said.
    #[track_caller]
    fn needs_rights(&self, args: &[&str], envs: &[(&str, &str)]) {
        let ran = self.noos(args, envs);
        let action = args.last().expect("an action");
        assert_eq!(
            ran.stderr,
            needs_rights(action),
            "`noos {}` as a standard user said",
            args.join(" ")
        );
        assert_eq!(ran.code, Some(1), "`noos {}` exit code", args.join(" "));
        assert_eq!(ran.stdout, "", "`noos {}` printed", args.join(" "));
    }
}

/// Take away the profiles of earlier [`StandardUser`]s that Windows no longer has loaded.
const PROFILES_LEFT: &str = "Get-CimInstance Win32_UserProfile | Where-Object { \
                             $_.LocalPath -like '*\\noosdns*' -and -not $_.Loaded } | \
                             Remove-CimInstance";

impl Drop for StandardUser {
    fn drop(&mut self) {
        powershell(&format!(
            "Unregister-ScheduledTask -TaskName '{}' -Confirm:$false",
            self.task
        ));
        // Windows may still have it loaded, a while after its last logon ended: then the next
        // one takes it away, as `PROFILES_LEFT` says.
        powershell(&format!(
            "Get-CimInstance Win32_UserProfile | Where-Object {{ $_.LocalPath -like '*\\{}' }} | \
             Remove-CimInstance",
            self.name
        ));
        let _ = Command::new("net")
            .args(["user", &self.name, "/delete"])
            .output();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// --- The tests --------------------------------------------------------------------------------

/// Where a service is exposed in the network: on the node the test sets up, or on its member.
#[derive(Debug, Clone, Copy)]
enum Where {
    ThisNode,
    Member,
}

/// After `noos dns setup` from an elevated shell, which prints nothing, with a service `basalt`
/// with port 8080 exposed `place` in a network named `reno`: the NRPT has one rule more, which
/// sends every lookup of a name ending in `.noos` to `127.0.0.1`; `noos dns` is on, answering on
/// `127.0.0.1:53`; `Resolve-DnsName basalt.reno.noos` shows the address `noos dns` lists for
/// `basalt`; and `curl http://basalt.reno.noos:8080/` reaches it.
fn setup_reaches_basalt(place: Where) {
    let Some(machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let basalt = Http::serve_on(8080, "basalt");
    let exposing = match place {
        Where::ThisNode => &net.this,
        Where::Member => &net.member,
    };
    exposing.quiet(&["expose", "basalt", &basalt.tcp()]);

    net.this.setup();

    Snapshot::take().added_the_rule_to(&machine.before);
    net.this
        .until_dns(&listing(&[("basalt", FIRST, 8080, true)]));
    until_resolved("basalt.reno.noos", FIRST);
    until_curl("http://basalt.reno.noos:8080/", "basalt");
}

#[test]
fn setup_reaches_basalt_on_this_node_by_name() {
    setup_reaches_basalt(Where::ThisNode);
}

#[test]
fn setup_reaches_basalt_on_a_member_by_name() {
    setup_reaches_basalt(Where::Member);
}

/// With a service `next` exposed at `tcp:127.0.0.1:3000`, after `noos dns setup`,
/// `http://next.reno.noos:3000/` reaches it, and `http://next.reno.noos/` doesn't: nothing is
/// redirected on Windows, so a connection at port 80 of `next`'s address is refused, and `curl.exe`
/// exits 7, as it does when it can't connect.
///
/// A program outside noos may listen on port 80 of every address, as the HTTP server Windows has
/// built in (`http.sys`) does for IIS or a URL reservation of `http://+:80/`: then port 80 of
/// `next`'s address takes connections before `noos dns setup` already. On such a device the test
/// checks only that what answers there isn't `next`, which is what it answered before.
#[test]
fn next_is_reached_only_at_the_port_it_was_exposed_at() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let port_80_taken = TcpStream::connect_timeout(&at(FIRST, 80), WAIT).is_ok();
    if port_80_taken {
        eprintln!("note: something outside noos listens on {}", at(FIRST, 80));
    }
    let net = Network::start();
    let next = Http::serve_on(3000, "next at 3000");
    net.member.quiet(&["expose", "next", "tcp:127.0.0.1:3000"]);

    net.this.setup();

    net.this.until_dns(&listing(&[("next", FIRST, 3000, true)]));
    until_curl("http://next.reno.noos:3000/", "next at 3000");
    clear_dns_cache();
    let (code, printed) = curl("http://next.reno.noos/");
    assert!(
        !printed.contains("next at 3000"),
        "`curl.exe http://next.reno.noos/` reached next: exited {code:?} printing {printed:?}"
    );
    if !port_80_taken {
        assert_eq!(
            (code, printed.as_str()),
            (Some(7), ""),
            "`curl.exe http://next.reno.noos/` can't connect"
        );
        refused(at(FIRST, 80));
    }
    drop(next);
}

/// A name that doesn't end in `.noos` resolves as before `noos dns setup`, for every program:
/// `localhost` and this device's own name to the same addresses, and a name on the internet,
/// which the NRPT rule doesn't cover, to an address still.
#[test]
fn names_not_ending_in_noos_resolve_as_before() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let host = std::env::var("COMPUTERNAME").expect("COMPUTERNAME");
    let local: Vec<(String, Vec<String>)> = ["localhost", host.as_str()]
        .into_iter()
        .map(|name| (name.to_owned(), host_addresses(name)))
        .filter(|(_, found)| !found.is_empty())
        .collect();
    let internet = !host_addresses("github.com").is_empty();
    let net = Network::start();
    let next = Http::serve_on(free_port(), "next");
    net.this.quiet(&["expose", "next", &next.tcp()]);

    net.this.setup();

    until_curl(&format!("http://next.reno.noos:{}/", next.port), "next");
    for (name, found) in &local {
        assert_eq!(&host_addresses(name), found, "{name} resolves as before");
    }
    if internet {
        let deadline = Instant::now() + WAIT;
        while host_addresses("github.com").is_empty() {
            assert!(Instant::now() < deadline, "github.com resolves as before");
            thread::sleep(Duration::from_millis(200));
        }
        assert_eq!(
            resolve_dns_name("github.com").map(|found| found.is_empty()),
            Some(false),
            "`Resolve-DnsName github.com` shows an address"
        );
    } else {
        assert!(!on_ci(), "CI's runners resolve github.com");
    }
}

/// The rule `noos dns setup` adds is kept by Windows, not by the node: with the node stopped,
/// `Get-DnsClientNrptRule` still shows it.
#[test]
fn the_rule_is_kept_by_windows_with_the_node_stopped() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    net.this.setup();
    let set_up = Snapshot::take();
    set_up.added_the_rule_to(&machine.before);

    net.this.stop();
    let deadline = Instant::now() + WAIT;
    while net.this.running() {
        assert!(Instant::now() < deadline, "the node stopped");
        thread::sleep(Duration::from_millis(50));
    }

    assert_eq!(noos_rules(), [NOOS_RULE], "Windows keeps the rule");
    assert_eq!(
        Snapshot::take(),
        set_up,
        "the device is as the setup left it"
    );
}

/// Running `noos dns setup` again succeeds, prints nothing, and changes nothing: the NRPT has the
/// one rule still, `noos dns` lists the same, and the service is reached by name as before.
#[test]
fn setup_again_succeeds_and_changes_nothing() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let basalt = Http::serve_on(8080, "basalt");
    net.member.quiet(&["expose", "basalt", &basalt.tcp()]);
    net.this.setup();
    let expected = listing(&[("basalt", FIRST, 8080, true)]);
    net.this.until_dns(&expected);
    let set_up = Snapshot::take();
    set_up.added_the_rule_to(&machine.before);

    net.this.setup();

    assert_eq!(
        Snapshot::take(),
        set_up,
        "the device is as the first setup left it"
    );
    assert_eq!(net.this.dns(), expected);
    until_resolved("basalt.reno.noos", FIRST);
    until_curl("http://basalt.reno.noos:8080/", "basalt");
}

/// When the node answers on a port other than 53, `noos dns setup` fails with `Windows sends
/// lookups only to port 53; unset NOOS_DNS_ADDRESS or give it port 53`, exit 1, and changes
/// nothing: with no node running, where `NOOS_DNS_ADDRESS` would have one answer, it starts no
/// node; with one running, which answers where its `NOOS_DNS_ADDRESS` said when it started, even
/// when the command itself has none, `noos dns` stays off, or on, as it was.
#[test]
fn setup_fails_when_the_node_answers_on_another_port() {
    let Some(machine) = Machine::take() else {
        return;
    };
    for address in [
        format!("127.0.0.1:{}", free_port()),
        "127.0.0.1:5380".to_owned(),
        format!("localhost:{}", free_port()),
        format!("[::1]:{}", free_port()),
    ] {
        let mut stopped = Node::new();
        stopped.env("NOOS_DNS_ADDRESS", &address);
        stopped.fails(&["dns", "setup"], NOT_PORT_53);
        assert!(!stopped.running(), "{address}: no node is running");
        assert!(
            !stopped.noos_home().exists(),
            "{address}: no node started, and nothing of noos's was written"
        );
        assert_eq!(
            Snapshot::take(),
            machine.before,
            "{address}: the device is as it was"
        );
    }

    for on in [false, true] {
        let mut net = Network::start();
        let port = free_port();
        net.this.stop();
        net.this.answer_on(port);
        let server = format!("127.0.0.1:{port}");
        net.this.start_as_user();
        let shown = if on {
            net.this.quiet(&["dns", "on"]);
            net.this
                .until_dns_first_line(&format!("on, answering on {server}"))
        } else {
            net.this.until_dns_first_line("off")
        };
        for unset in [false, true] {
            if unset {
                net.this.unset("NOOS_DNS_ADDRESS");
            }

            net.this.fails(&["dns", "setup"], NOT_PORT_53);

            assert!(net.this.running(), "the node still runs");
            assert_eq!(
                net.this.dns(),
                shown,
                "on: {on}, NOOS_DNS_ADDRESS unset for the command: {unset}: `noos dns` is as it \
                 was"
            );
            assert_eq!(
                Snapshot::take(),
                machine.before,
                "on: {on}, unset: {unset}: the device is as it was"
            );
        }
    }
}

/// `noos dns remove` from an elevated shell prints nothing, undoes everything `noos dns setup`
/// did, and turns `noos dns` off: the NRPT is as it was, `Resolve-DnsName` no longer shows the
/// service's address, and the names in `%ProgramData%` and `%ProgramFiles%` are as they were.
/// Running it again succeeds and changes nothing.
#[test]
fn remove_undoes_everything_setup_did() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let basalt = Http::serve_on(8080, "basalt");
    net.member.quiet(&["expose", "basalt", &basalt.tcp()]);
    net.this.setup();
    until_resolved("basalt.reno.noos", FIRST);

    net.this.remove();

    assert_eq!(net.this.dns(), "off\n");
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
    assert_eq!(
        noos_rules(),
        Vec::<String>::new(),
        "no NRPT rule covers `.noos`"
    );
    let deadline = Instant::now() + WAIT;
    loop {
        let found = resolve_dns_name("basalt.reno.noos");
        if !found.as_ref().is_some_and(|found| found.contains(&FIRST)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "`Resolve-DnsName basalt.reno.noos` still shows {found:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }

    net.this.remove();

    assert_eq!(net.this.dns(), "off\n", "after removing again");
    assert_eq!(
        Snapshot::take(),
        machine.before,
        "after removing again, the device is as it was"
    );
}

/// From an elevated shell, on a device that isn't set up, `noos dns remove` succeeds, prints
/// nothing, and changes nothing: it starts no node, and leaves `noos dns` on when `noos dns on`
/// turned it on.
#[test]
fn remove_on_a_device_that_is_not_set_up_changes_nothing() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let stopped = Node::new();
    stopped.remove();
    assert!(!stopped.running(), "no node is running");
    assert!(!stopped.noos_home().exists(), "no node started");
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");

    let net = Network::start();
    let basalt = Http::serve_on(8080, "basalt");
    net.member.quiet(&["expose", "basalt", &basalt.tcp()]);
    net.this.quiet(&["dns", "on"]);
    let expected = listing(&[("basalt", FIRST, 8080, true)]);
    net.this.until_dns(&expected);

    net.this.remove();

    assert_eq!(net.this.dns(), expected, "`noos dns` is still on");
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
}

/// Run from a shell that isn't elevated, `noos dns setup` and `noos dns remove` fail with `noos dns
/// <action> needs administrator rights`, exit 1, before anything else, and change nothing: they
/// start no node, and the NRPT is as it was. That comes before the port's check, so a node that
/// would answer on another port is refused for its rights all the same, and before whether the
/// device is set up, so `noos dns remove` is refused on a device that isn't.
#[test]
fn setup_and_remove_without_administrator_rights_change_nothing() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let user = StandardUser::create();
    for action in ["setup", "remove"] {
        for envs in [
            &[][..],
            &[("NOOS_DNS_ADDRESS", "127.0.0.1:53")],
            &[("NOOS_DNS_ADDRESS", "127.0.0.1:5380")],
        ] {
            user.needs_rights(&["dns", action], envs);

            assert!(
                !user.noos_home().exists(),
                "{action}, {envs:?}: no node started, and nothing of noos's was written"
            );
            assert_eq!(
                Snapshot::take(),
                machine.before,
                "{action}, {envs:?}: the device is as it was"
            );
        }
    }
}

/// Run from a shell that isn't elevated on a device that is set up, `noos dns remove` fails with
/// `needs administrator rights`, exit 1, and changes nothing: the NRPT keeps the rule, and the node
/// that was set up keeps `noos dns` on, its service reached by name.
#[test]
fn remove_without_administrator_rights_leaves_the_setup() {
    let Some(machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let basalt = Http::serve_on(8080, "basalt");
    net.member.quiet(&["expose", "basalt", &basalt.tcp()]);
    net.this.setup();
    let expected = listing(&[("basalt", FIRST, 8080, true)]);
    net.this.until_dns(&expected);
    let set_up = Snapshot::take();
    set_up.added_the_rule_to(&machine.before);
    let user = StandardUser::create();

    user.needs_rights(&["dns", "remove"], &[]);

    assert!(!user.noos_home().exists(), "no node started");
    assert_eq!(
        Snapshot::take(),
        set_up,
        "the device is as the setup left it"
    );
    assert_eq!(net.this.dns(), expected, "`noos dns` is still on");
    until_resolved("basalt.reno.noos", FIRST);
    until_curl("http://basalt.reno.noos:8080/", "basalt");
}

/// The groups a command run on `node` by `member`, as `noos run`, acts as, as `whoami /groups /fo
/// csv` shows them: one line each. The node runs it as itself, so they are its groups.
#[track_caller]
fn groups_of_the_node(node: &Node, member: &Node) -> Vec<String> {
    let lines = run_on(node, member, &["whoami", "/groups", "/fo", "csv"]);
    lines.lines().map(str::to_owned).collect()
}

/// What `noos run <node> -- <command>` on `member` printed, once it ran: retried for up to 10
/// seconds, until `member` reaches `node`.
#[track_caller]
fn run_on(node: &Node, member: &Node, command: &[&str]) -> String {
    let id = node.id();
    let mut args = vec!["run", id.as_str(), "--"];
    args.extend_from_slice(command);
    let deadline = Instant::now() + WAIT;
    loop {
        let output = member.output(&args);
        if output.status.success() {
            return String::from_utf8_lossy(&output.stdout).into_owned();
        }
        assert!(
            Instant::now() < deadline,
            "`noos {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        thread::sleep(Duration::from_millis(200));
    }
}

/// Expect `groups`, as [`groups_of_the_node`] gives them, not to act as an administrator: the
/// Administrators group, `S-1-5-32-544`, is not among the groups it acts as, but, at most, a group
/// used for deny only.
#[track_caller]
fn not_an_administrator(groups: &[String], what: &str) {
    assert!(
        groups.iter().any(|line| line.contains("S-1-5-32-545")),
        "{what}: `whoami /groups` shows the node's groups, Users among them:\n{}",
        groups.join("\n")
    );
    for line in groups
        .iter()
        .filter(|line| line.contains("\"S-1-5-32-544\""))
    {
        assert!(
            line.contains("Group used for deny only") && !line.contains("Enabled group"),
            "{what}: the node acts as an administrator: {line}"
        );
    }
}

/// From an elevated shell with no node running, `noos dns setup` starts the node, which runs as
/// the user, not as an administrator: a command it runs for a member is this user's, and doesn't
/// act as the Administrators group. So is the node `noos dns remove` starts to turn `noos dns`
/// off.
#[test]
fn setup_and_remove_start_a_node_that_runs_as_the_user_not_as_an_administrator() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    assert!(elevated(), "this test runs as an administrator");
    let user = run_ok("whoami", &[]).trim().to_owned();
    let this = Node::new();

    this.setup();

    assert!(this.running(), "`noos dns setup` started the node");
    this.until_dns_first_line(&format!("on, answering on {SERVER}"));
    let member = Node::member();
    this.invite(&member);
    this.quiet(&["accept-runs", "add", &member.id()]);
    assert_eq!(
        run_on(&this, &member, &["whoami"]).trim(),
        user,
        "the node runs as this user"
    );
    not_an_administrator(&groups_of_the_node(&this, &member), "after setup");

    this.stop();
    let deadline = Instant::now() + WAIT;
    while this.running() {
        assert!(Instant::now() < deadline, "the node stopped");
        thread::sleep(Duration::from_millis(50));
    }

    this.remove();

    assert!(this.running(), "`noos dns remove` started the node");
    assert_eq!(this.dns(), "off\n");
    assert_eq!(
        run_on(&this, &member, &["whoami"]).trim(),
        user,
        "the node runs as this user"
    );
    not_an_administrator(&groups_of_the_node(&this, &member), "after remove");
}

/// While the device is set up, any other command that starts the node from an elevated shell,
/// here `noos dns`, starts it as the user, not as an administrator, as `noos dns setup` does: what
/// it runs for a member is this user's, and doesn't act as the Administrators group.
#[test]
fn while_set_up_an_elevated_command_starts_the_node_as_the_user_not_as_an_administrator() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    assert!(elevated(), "this test runs as an administrator");
    let user = run_ok("whoami", &[]).trim().to_owned();
    let this = Node::new();
    this.setup();
    let member = Node::member();
    this.invite(&member);
    this.quiet(&["accept-runs", "add", &member.id()]);
    this.stop();
    let deadline = Instant::now() + WAIT;
    while this.running() {
        assert!(Instant::now() < deadline, "the node stopped");
        thread::sleep(Duration::from_millis(50));
    }

    this.until_dns_first_line(&format!("on, answering on {SERVER}"));

    assert!(this.running(), "`noos dns` started the node");
    assert_eq!(
        run_on(&this, &member, &["whoami"]).trim(),
        user,
        "the node runs as this user"
    );
    not_an_administrator(&groups_of_the_node(&this, &member), "after `noos dns`");

    this.remove();

    assert_eq!(this.dns(), "off\n");
}

/// The message of `noos dns setup` and `noos dns remove` when the running node runs as an
/// administrator.
const ADMINISTRATOR_NODE: &str = "noos: the running node has administrator rights; stop it with \
                                  `noos stop` and start it from a shell that isn't elevated\n";

/// The message of `noos start` and `noos start --foreground` from an elevated shell while the
/// device is set up.
const START_ELEVATED: &str = "noos: this device is set up with noos dns setup, so the node can't \
                              run as an administrator; start it from a shell that isn't elevated\n";

/// Wait up to 10 seconds for `foreground`, a `noos start --foreground`, to end after `noos stop`,
/// and expect it to exit 0.
#[track_caller]
fn stop_in_the_foreground(this: &Node, foreground: &mut std::process::Child) {
    this.stop();
    let deadline = Instant::now() + WAIT;
    let status = loop {
        if let Some(status) = foreground.try_wait().expect("poll it") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = foreground.kill();
            panic!("`noos start --foreground` was still running after `noos stop`");
        }
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0), "it exits 0 after `noos stop`");
}

/// `noos start --foreground` from an elevated shell, which runs the node as an administrator as
/// it does on `main`, started and waited for until it answers.
fn start_in_the_foreground(this: &Node) -> std::process::Child {
    let mut foreground = this
        .command(&["start", "--foreground"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start a foreground node");
    let deadline = Instant::now() + WAIT;
    while !this.running() {
        assert!(
            Instant::now() < deadline,
            "the foreground node answers on its socket"
        );
        assert!(
            foreground.try_wait().expect("poll it").is_none(),
            "`noos start --foreground` is still running"
        );
        thread::sleep(Duration::from_millis(50));
    }
    foreground
}

/// While the device is set up, `noos start` and `noos start --foreground` from an elevated shell
/// refuse, since the node would run as an administrator and serve members as one: they fail
/// with `this device is set up with noos dns setup, so the node can't run as an administrator;
/// start it from a shell that isn't elevated`, exit 1, print nothing, and start no node. That is
/// the sequence `noos dns setup`, `noos stop`, `noos start --foreground` in one elevated shell.
/// `noos dns remove` from it then succeeds, starting the node as the user to turn `noos dns` off,
/// and leaves the device as it was; after it, an elevated `noos start --foreground` runs as on
/// `main` again. `noos dns setup` doesn't reuse that node, which runs as an administrator: it
/// fails with `the running node has administrator rights; stop it with `noos stop` and start it
/// from a shell that isn't elevated`, exit 1, and changes nothing.
#[test]
fn an_elevated_start_is_refused_while_the_device_is_set_up() {
    let Some(machine) = Machine::take() else {
        return;
    };
    assert!(elevated(), "this test runs as an administrator");
    let this = Node::new();
    this.setup();
    this.stop();
    let deadline = Instant::now() + WAIT;
    while this.running() {
        assert!(Instant::now() < deadline, "the node stopped");
        thread::sleep(Duration::from_millis(50));
    }

    for args in [&["start", "--foreground"][..], &["start"]] {
        let output = this.output(args);

        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            START_ELEVATED,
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
        assert!(!this.running(), "`noos {}` started no node", args.join(" "));
        Snapshot::take().added_the_rule_to(&machine.before);
    }

    this.remove();

    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
    assert_eq!(this.dns(), "off\n");
    this.stop();
    let deadline = Instant::now() + WAIT;
    while this.running() {
        assert!(Instant::now() < deadline, "the node stopped");
        thread::sleep(Duration::from_millis(50));
    }

    let mut foreground = start_in_the_foreground(&this);
    let output = this.output(&["dns", "setup"]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        ADMINISTRATOR_NODE,
        "`noos dns setup` said"
    );
    assert_eq!(output.status.code(), Some(1), "`noos dns setup` exit code");
    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
    assert_eq!(this.dns(), "off\n", "`noos dns` is still off");
    stop_in_the_foreground(&this, &mut foreground);
}

/// On a device that isn't set up, a command run from an elevated shell, here `noos invite`, starts
/// the node as on `main`, as an administrator. `noos dns setup` from that shell then refuses to
/// reuse it, with `the running node has administrator rights; stop it with `noos stop` and start
/// it from a shell that isn't elevated`, exit 1, changing nothing; and `noos dns remove`, with
/// nothing to undo, succeeds, prints nothing, and changes nothing either.
#[test]
fn after_an_elevated_invite_setup_refuses_and_remove_does_nothing() {
    let Some(machine) = Machine::take() else {
        return;
    };
    assert!(elevated(), "this test runs as an administrator");
    let this = Node::new();
    let member = Node::member();
    this.invite(&member);
    assert!(this.running(), "`noos invite` started the node");

    this.fails(&["dns", "setup"], ADMINISTRATOR_NODE);

    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
    assert_eq!(this.dns(), "off\n", "`noos dns` is still off");

    this.remove();

    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
    assert!(this.running(), "the node still runs");
    assert_eq!(this.dns(), "off\n", "`noos dns` is still off");
}
