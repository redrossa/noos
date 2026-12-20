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

const LABEL: &str = "com.github.redrossa.noos.loopback";

const RESOLVER: &str = "/etc/resolver/noos";

const LAUNCH_DAEMONS: &str = "/Library/LaunchDaemons/";

const HELPER: &str = "/Library/PrivilegedHelperTools/com.github.redrossa.noos.loopback";

const STATE_DIR: &str = "/Library/Application Support/noos";

const ANCHOR: &str = "com.apple/noos";

const WAIT: Duration = Duration::from_secs(10);

const ATTEMPT: Duration = Duration::from_secs(2);

const FIRST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);
const LAST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 254);

fn needs_rights(action: &str) -> String {
    format!("noos: noos dns {action} needs administrator rights\n")
}

fn added() -> BTreeSet<Ipv4Addr> {
    (u32::from(FIRST)..=u32::from(LAST))
        .map(Ipv4Addr::from)
        .collect()
}

fn is_noos(address: Ipv4Addr) -> bool {
    address.octets()[..2] == [127, 77]
}

fn on_ci() -> bool {
    std::env::var_os("CI").is_some_and(|value| !value.is_empty())
}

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

fn sudo(args: &[&str]) -> (bool, String) {
    let mut all = vec!["-n"];
    all.extend_from_slice(args);
    run("sudo", &all)
}

fn loopback() -> BTreeSet<Ipv4Addr> {
    run("ifconfig", &["lo0"])
        .1
        .lines()
        .filter_map(|line| line.trim().strip_prefix("inet "))
        .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .collect()
}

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

fn job() -> Option<String> {
    let (ok, shown) = sudo(&["launchctl", "print", &format!("system/{LABEL}")]);
    ok.then_some(shown)
}

fn job_path() -> Option<PathBuf> {
    job()?
        .lines()
        .find_map(|line| line.trim().strip_prefix("path = ").map(PathBuf::from))
}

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

fn looked_up(name: &str) -> Vec<String> {
    run("dscacheutil", &["-q", "host", "-a", "name", name])
        .1
        .lines()
        .filter_map(|line| line.trim().strip_prefix("ip_address:"))
        .map(|address| address.trim().to_owned())
        .collect()
}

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

#[track_caller]
fn unreachable(addr: SocketAddr) {
    assert!(
        TcpStream::connect_timeout(&addr, ATTEMPT).is_err(),
        "a connection to {addr} is made"
    );
}

#[track_caller]
fn not_reached(addr: SocketAddr, label: &str) {
    assert_ne!(
        get(addr).as_deref(),
        Ok(label),
        "a connection to {addr} reaches {label:?}"
    );
}

static MACHINE: Mutex<()> = Mutex::new(());

struct Machine {
    before: Snapshot,
    _held: MutexGuard<'static, ()>,
}

impl Machine {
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

fn is_set_up() -> bool {
    Path::new(RESOLVER).exists()
        || job().is_some()
        || loopback().into_iter().any(is_noos)
        || !noos_files().is_empty()
}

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

fn pf_status() -> String {
    sudo(&["pfctl", "-s", "info"])
        .1
        .lines()
        .find_map(|line| line.strip_prefix("Status:"))
        .and_then(|status| status.split_whitespace().next())
        .unwrap_or("unknown")
        .to_owned()
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    pf_conf: String,
    pf_status: String,
    rules: BTreeMap<String, Vec<String>>,
    app_firewall: Vec<String>,
    resolvers: BTreeSet<String>,
    loopback: BTreeSet<Ipv4Addr>,
    job: Option<PathBuf>,
    noos_files: BTreeSet<PathBuf>,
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

struct Node {
    home: TempDir,
    envs: Vec<(String, String)>,
    exe: PathBuf,
    files: Option<u32>,
    umask: Option<u32>,
}

impl Node {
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

    fn answer_on(&mut self, port: u16) {
        self.env("NOOS_DNS_ADDRESS", &format!("127.0.0.1:{port}"));
    }

    fn env(&mut self, key: &str, value: &str) {
        self.envs.retain(|(set, _)| set != key);
        self.envs.push((key.to_owned(), value.to_owned()));
    }

    fn server(&self) -> String {
        self.envs
            .iter()
            .find(|(key, _)| key == "NOOS_DNS_ADDRESS")
            .map(|(_, value)| value.clone())
            .expect("a NOOS_DNS_ADDRESS")
    }

    fn dns_port(&self) -> String {
        self.server()
            .rsplit_once(':')
            .map(|(_, port)| port.to_owned())
            .expect("a port")
    }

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

    fn noos_home(&self) -> PathBuf {
        self.home.path().join("noos")
    }

    fn output(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run the noos binary")
    }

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

    #[track_caller]
    fn quiet(&self, args: &[&str]) {
        assert_eq!(
            self.stdout_of(args),
            "",
            "`noos {}` printed",
            args.join(" ")
        );
    }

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

    fn dns(&self) -> String {
        self.stdout_of(&["dns"])
    }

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

    fn invite(&self, member: &Node) {
        let code = self.stdout_of(&["invite"]);
        member.quiet(&["join", code.trim()]);
    }

    #[track_caller]
    fn setup(&self) {
        self.quiet(&["dns", "setup"]);
    }

    fn stop(&self) {
        let _ = self.output(&["stop"]);
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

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

struct Network {
    this: Node,
    member: Node,
}

impl Network {
    fn start() -> Self {
        Self::start_with(|_| ())
    }

    fn start_with(change: impl FnOnce(&mut Node)) -> Self {
        let mut this = Node::new();
        change(&mut this);
        let member = Node::new();
        this.invite(&member);
        this.quiet(&["net", "name", "reno"]);
        Self { this, member }
    }
}

struct Http {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Http {
    fn serve(label: &'static str) -> Self {
        Self::serve_on(free_port(), label)
    }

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

    fn tcp(&self) -> String {
        format!("tcp:127.0.0.1:{}", self.port)
    }
}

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

struct SudoStub {
    dir: TempDir,
}

#[derive(Debug, Clone, Copy)]
enum Refusal {
    WrongPassword,
    Cancelled,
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

    fn put_on(&self, node: &mut Node) {
        let path = std::env::join_paths(std::iter::once(self.dir.path().to_path_buf()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .expect("a PATH");
        node.env("PATH", &path.to_string_lossy());
    }

    fn ran(&self) -> bool {
        self.dir.path().join("runs").exists()
    }
}

fn at(address: Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr::from((address, port))
}

fn other_ports() -> Vec<u16> {
    vec![80, 1, 22, 443, 8080, 65535, free_port()]
}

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

#[test]
fn each_address_goes_to_its_own_service_at_any_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let (a, b) = (Http::serve("a on this node"), Http::serve("b on a member"));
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

#[test]
fn setup_is_kept_by_macos() {
    let Some(_machine) = Machine::take() else {
        return;
    };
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
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a listener");
    let addr = listener.local_addr().expect("its address");
    let _client = TcpStream::connect_timeout(&addr, WAIT).expect("connect to the listener");
    listener
        .accept()
        .expect("the listener takes the connection");
}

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

#[test]
fn setup_while_the_node_cannot_answer_points_lookups_there_all_the_same() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let held = net.this.dns_port().parse::<u16>().expect("a port");
    let busy = Http::serve("answered while held");
    net.this.quiet(&["expose", "held", &busy.tcp()]);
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

        clean(&machine.before);
    }
}

#[test]
fn an_address_above_127_77_0_254_is_not_listening_on_a_mac() {
    let Some(_machine) = Machine::take() else {
        return;
    };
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
    for port in [above.port].into_iter().chain(other_ports()) {
        not_reached(at(beyond, port), "above it");
    }
    assert_eq!(net.this.dns(), expected);
}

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

#[test]
fn a_node_with_256_files_serves_with_dns_on_and_after_setup() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start_with(|node| node.files = Some(256));
    let server = Http::serve("few files");
    net.this.quiet(&["expose", "next", &server.tcp()]);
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

struct TimeZone {
    before: PathBuf,
}

impl TimeZone {
    fn take() -> Self {
        Self {
            before: std::fs::read_link("/etc/localtime").expect("/etc/localtime is a link"),
        }
    }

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

fn break_the_node(node: &Node) -> impl FnOnce() {
    let record = node.noos_home().join("network.json");
    let saved = std::fs::read(&record).expect("read the network record");
    std::fs::write(&record, "not a record").expect("break the network record");
    move || std::fs::write(&record, saved).expect("put the network record back")
}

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

const TEST_BOOT: &str = "NOOS_TEST_DNS_SETUP_BOOT";

fn is_disposable() -> bool {
    std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted")
        || std::env::var("NOOS_TEST_DISPOSABLE_MAC").as_deref() == Ok("1")
}

fn setup_token() -> String {
    let state = Path::new(STATE_DIR).join("dns-setup.state");
    sudo(&["cat", &state.to_string_lossy()])
        .1
        .lines()
        .find_map(|line| line.strip_prefix("token "))
        .map(str::to_owned)
        .expect("the setup keeps its pf enable reference")
}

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
    net.this.setup();
    until_job_ran();
    until_curl("http://next.reno.noos/", "across a restart");
    let loaded = pf_rules("");
    assert!(!loaded.is_empty(), "the setup loaded {}", "/etc/pf.conf");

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

#[test]
fn setup_with_a_restrictive_umask_reaches_a_service_at_any_port() {
    let Some(_machine) = Machine::take() else {
        return;
    };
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

struct DnsServer {
    domain: String,
    resolver: PathBuf,
    made: Option<u64>,
    asked: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl DnsServer {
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

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Drop for DnsServer {
    fn drop(&mut self) {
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

fn flush_dns_cache() {
    sudo(&["dscacheutil", "-flushcache"]);
    sudo(&["killall", "-HUP", "mDNSResponder"]);
}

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

const THEIR_RULE: &str =
    "rdr pass on lo0 inet proto tcp from any to 127.78.0.1 port 9 -> 127.0.0.1 port 9\n";

struct TheirRules {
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
