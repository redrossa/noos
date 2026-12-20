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

const UNIT: &str = "noos-dns.service";

const TABLE: &str = "table ip noos";

const WAIT: Duration = Duration::from_secs(10);

const ATTEMPT: Duration = Duration::from_secs(2);

const FIRST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

fn needs_rights(action: &str) -> String {
    format!("noos: noos dns {action} needs administrator rights\n")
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

fn restart_resolved() -> bool {
    sudo(&["systemctl", "reset-failed", "systemd-resolved.service"]);
    sudo(&["systemctl", "restart", "systemd-resolved.service"]).0
}

fn sudo_works() -> bool {
    Command::new("sudo")
        .args(["-n", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn resolved_running() -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", "systemd-resolved.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn has_nft() -> bool {
    sudo(&["nft", "--version"]).0
}

fn ruleset() -> String {
    sudo(&["nft", "-s", "list", "ruleset"]).1
}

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

fn has_table() -> bool {
    tables(&ruleset()).contains_key(TABLE)
}

fn unit_property(property: &str) -> String {
    run("systemctl", &["show", "-p", property, "--value", UNIT])
        .1
        .trim()
        .to_owned()
}

fn unit_known() -> bool {
    unit_property("LoadState") != "not-found"
}

fn unit_enabled() -> (bool, String) {
    run("systemctl", &["is-enabled", UNIT])
}

fn unit_program() -> Option<PathBuf> {
    let shown = unit_property("ExecStart");
    let rest = shown.split("path=").nth(1)?;
    let path = rest.split([' ', ';']).next()?.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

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

fn reaches(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, ATTEMPT).is_ok()
}

#[track_caller]
fn unreachable(addr: SocketAddr) {
    assert!(
        TcpStream::connect_timeout(&addr, ATTEMPT).is_err(),
        "a connection to {addr} is made"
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

fn is_set_up() -> bool {
    unit_known()
        || has_table()
        || run("resolvectl", &["domain"])
            .1
            .split_whitespace()
            .any(|domain| domain == "~noos")
}

const SYSCTLS: [&str; 3] = [
    "/proc/sys/net/ipv4/conf/all/route_localnet",
    "/proc/sys/net/ipv4/conf/lo/route_localnet",
    "/proc/sys/net/ipv4/ip_forward",
];

const TREES: [&str; 5] = [
    "/etc/systemd",
    "/run/systemd/system",
    "/run/systemd/network",
    "/run/systemd/resolved.conf.d",
    "/etc/resolv.conf",
];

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

#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Folder {
        mode: u32,
        uid: u32,
    },
    File {
        mode: u32,
        uid: u32,
        text: Option<Vec<u8>>,
    },
    Link(PathBuf),
}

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

fn names(folder: &str) -> BTreeSet<String> {
    std::fs::read_dir(folder).map_or_default(|entries| {
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    })
}

fn links() -> BTreeSet<String> {
    run("ip", &["-o", "link", "show"])
        .1
        .lines()
        .filter_map(|line| line.split(':').nth(1))
        .map(|name| name.trim().split('@').next().unwrap_or_default().to_owned())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    ruleset: String,
    resolved: (String, String),
    links: BTreeSet<String>,
    files: BTreeMap<PathBuf, Entry>,
    folders: BTreeMap<String, BTreeSet<String>>,
    sysctls: BTreeMap<String, String>,
    unit: String,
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

fn free_low_port() -> u16 {
    (1..1024)
        .find(|port| {
            TcpStream::connect_timeout(&at(Ipv4Addr::LOCALHOST, *port), ATTEMPT)
                .is_err_and(|err| err.kind() == std::io::ErrorKind::ConnectionRefused)
        })
        .expect("a port below 1024 that nothing listens on")
}

struct Node {
    home: TempDir,
    envs: Vec<(String, String)>,
    exe: PathBuf,
    umask: Option<u32>,
}

impl Node {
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

    fn dns_port(&self) -> u16 {
        self.server()
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse().ok())
            .expect("a port")
    }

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

struct Http;

impl Http {
    fn serve(label: &'static str) -> Server {
        Self::serve_on(free_port(), label)
    }

    fn serve_on(port: u16, label: &'static str) -> Server {
        Server::serve_on(port, answer_http, label)
    }
}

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
    vec![80, 1, 22, 443, 8080, 40_000, 65535, free_port()]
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

#[test]
fn setup_is_kept_by_the_system() {
    let Some(_machine) = Machine::take() else {
        return;
    };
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

const ORDINARY: Ipv4Addr = Ipv4Addr::new(127, 78, 9, 9);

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

#[test]
fn setup_while_the_node_cannot_answer_points_lookups_there_all_the_same() {
    let Some(_machine) = Machine::take() else {
        return;
    };
    let net = Network::start();
    let held = net.this.dns_port();
    let busy = Http::serve("answered while held");
    net.this.quiet(&["expose", "held", &busy.tcp()]);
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

struct Sink {
    port: u16,
    got: Arc<Mutex<Vec<u8>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Sink {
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

        clean(&machine.before);
    }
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
