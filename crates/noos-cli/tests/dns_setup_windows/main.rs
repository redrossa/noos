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

const WAIT: Duration = Duration::from_secs(10);

const AS_USER: Duration = Duration::from_secs(60);

const FIRST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

const SERVER: &str = "127.0.0.1:53";

const NOOS_RULE: &str = ".noos -> 127.0.0.1";

fn needs_rights(action: &str) -> String {
    format!("noos: noos dns {action} needs administrator rights\n")
}

const NOT_PORT_53: &str =
    "noos: Windows sends lookups only to port 53; unset NOOS_DNS_ADDRESS or give it port 53\n";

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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct NrptRule {
    name: String,
    namespace: String,
    name_servers: String,
    rest: String,
}

impl NrptRule {
    fn shown(&self) -> String {
        format!("{} -> {}", self.namespace, self.name_servers)
    }

    fn is_noos(&self) -> bool {
        self.namespace.to_ascii_lowercase().contains("noos")
    }
}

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

fn noos_rules() -> Vec<String> {
    nrpt_rules()
        .iter()
        .filter(|rule| rule.is_noos())
        .map(NrptRule::shown)
        .collect()
}

fn clear_dns_cache() {
    powershell("Clear-DnsClientCache");
}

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

fn at(address: Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr::from((address, port))
}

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

fn port_53_is_free() -> bool {
    let server = at(Ipv4Addr::LOCALHOST, 53);
    UdpSocket::bind(server).is_ok() && TcpListener::bind(server).is_ok()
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

static MACHINE: Mutex<()> = Mutex::new(());

struct Machine {
    before: Snapshot,
    _held: MutexGuard<'static, ()>,
}

impl Machine {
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

fn folders() -> Vec<PathBuf> {
    ["ProgramData", "ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect()
}

fn noos_names(folder: &Path) -> BTreeSet<String> {
    std::fs::read_dir(folder).map_or_else(
        |_| BTreeSet::new(),
        |entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.to_ascii_lowercase().contains("noos"))
                .collect()
        },
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    rules: BTreeSet<NrptRule>,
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

fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    const FIRST_PORT: u16 = 20_000;
    const COUNT: u16 = 12_000;

    let start = u16::try_from(std::process::id() & u32::from(u16::MAX)).expect("16 bits") % COUNT;
    loop {
        let port = FIRST_PORT + (start + NEXT.fetch_add(1, Ordering::SeqCst) % COUNT) % COUNT;
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
            && UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
        {
            return port;
        }
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(future)
}

struct Node {
    home: TempDir,
    envs: Vec<(String, String)>,
}

impl Node {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().expect("a NOOS_HOME"),
            envs: Vec::new(),
        }
    }

    fn member() -> Self {
        let mut node = Self::new();
        node.answer_on(free_port());
        node
    }

    fn answer_on(&mut self, port: u16) {
        self.env("NOOS_DNS_ADDRESS", &format!("127.0.0.1:{port}"));
    }

    fn env(&mut self, key: &str, value: &str) {
        self.unset(key);
        self.envs.push((key.to_owned(), value.to_owned()));
    }

    fn unset(&mut self, key: &str) {
        self.envs.retain(|(set, _)| set != key);
    }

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

    fn noos_home(&self) -> PathBuf {
        self.home.path().join("noos")
    }

    fn config(&self) -> Config {
        let home = self.noos_home().display().to_string();
        Config::from_vars(|name| (name == "NOOS_HOME").then(|| home.clone()))
            .expect("a config for the node")
    }

    fn running(&self) -> bool {
        let config = self.config();
        block_on(Client::connect(&config)).is_ok()
    }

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

    fn invite(&self, member: &Node) {
        let code = self.stdout_of(&["invite"]);
        member.quiet(&["join", code.trim()]);
    }

    #[track_caller]
    fn setup(&self) {
        self.quiet(&["dns", "setup"]);
    }

    #[track_caller]
    fn remove(&self) {
        self.quiet(&["dns", "remove"]);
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

fn listing(lines: &[(&str, Ipv4Addr, u16, bool)]) -> String {
    use std::fmt::Write as _;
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
        let this = Node::new();
        let member = Node::member();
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

#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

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

    fn noos_home(&self) -> PathBuf {
        self.dir.join("home")
    }

    fn noos(&self, args: &[&str], envs: &[(&str, &str)]) -> Ran {
        use std::fmt::Write as _;
        let file = |name: &str| self.dir.join(name).display().to_string();
        for name in ["stdout.txt", "stderr.txt", "code.txt", "code.tmp"] {
            let _ = std::fs::remove_file(self.dir.join(name));
        }
        let mut script = String::from("@echo off\r\n");
        let _ = writeln!(script, "set \"NOOS_HOME={}\"\r", self.noos_home().display());
        script.push_str("set \"NOOS_NETWORK=local\"\r\n");
        script.push_str("set \"NOOS_DNS_ADDRESS=\"\r\n");
        for (key, value) in envs {
            let _ = writeln!(script, "set \"{key}={value}\"\r");
        }
        let _ = writeln!(
            script,
            "\"{}\" {} > \"{}\" 2> \"{}\"\r",
            file("noos.exe"),
            args.join(" "),
            file("stdout.txt"),
            file("stderr.txt")
        );
        let _ = writeln!(script, "> \"{}\" echo %ERRORLEVEL%\r", file("code.tmp"));
        let _ = writeln!(
            script,
            "move /y \"{}\" \"{}\" > nul\r",
            file("code.tmp"),
            file("code.txt")
        );
        std::fs::write(self.dir.join("job.cmd"), script).expect("write the job");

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
            std::fs::read(self.dir.join(name)).map_or_else(
                |_| String::new(),
                |bytes| String::from_utf8_lossy(&bytes).into_owned(),
            )
        };
        Ran {
            code: read("code.txt").trim().parse().ok(),
            stdout: read("stdout.txt"),
            stderr: read("stderr.txt"),
        }
    }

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

const PROFILES_LEFT: &str = "Get-CimInstance Win32_UserProfile | Where-Object { \
                             $_.LocalPath -like '*\\noosdns*' -and -not $_.Loaded } | \
                             Remove-CimInstance";

impl Drop for StandardUser {
    fn drop(&mut self) {
        powershell(&format!(
            "Unregister-ScheduledTask -TaskName '{}' -Confirm:$false",
            self.task
        ));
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

#[derive(Debug, Clone, Copy)]
enum Where {
    ThisNode,
    Member,
}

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
    let server = Http::serve_on(3000, "next at 3000");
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
    drop(server);
}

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
    let server = Http::serve_on(free_port(), "next");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    until_curl(&format!("http://next.reno.noos:{}/", server.port), "next");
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

#[track_caller]
fn groups_of_the_node(node: &Node, member: &Node) -> Vec<String> {
    let lines = run_on(node, member, &["whoami", "/groups", "/fo", "csv"]);
    lines.lines().map(str::to_owned).collect()
}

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

#[track_caller]
fn not_an_administrator(groups: &[String], what: &str) {
    for line in groups {
        assert!(
            !line.contains("\"S-1-16-12288\"") && !line.contains("\"S-1-16-16384\""),
            "{what}: the node runs at a high integrity level: {line}"
        );
    }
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

#[test]
fn an_elevated_foreground_start_runs_the_node_without_administrator_rights_while_set_up() {
    let Some(machine) = Machine::take() else {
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

    let mut foreground = start_in_the_foreground(&this);

    Snapshot::take().added_the_rule_to(&machine.before);
    assert_eq!(
        run_on(&this, &member, &["whoami"]).trim(),
        user,
        "the node runs as this user"
    );
    not_an_administrator(
        &groups_of_the_node(&this, &member),
        "`noos start --foreground`",
    );
    stop_in_the_foreground(&this, &mut foreground);

    this.quiet(&["start"]);
    assert!(this.running(), "`noos start` started the node");
    not_an_administrator(&groups_of_the_node(&this, &member), "`noos start`");

    this.remove();

    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
    assert_eq!(this.dns(), "off\n");
}

#[test]
fn an_elevated_invite_then_setup_runs_the_node_as_the_user_not_as_an_administrator() {
    let Some(machine) = Machine::take() else {
        return;
    };
    assert!(elevated(), "this test runs as an administrator");
    let user = run_ok("whoami", &[]).trim().to_owned();
    let this = Node::new();
    let member = Node::member();

    this.invite(&member);

    assert!(this.running(), "`noos invite` started the node");
    this.quiet(&["accept-runs", "add", &member.id()]);
    assert_eq!(
        run_on(&this, &member, &["whoami"]).trim(),
        user,
        "the node runs as this user"
    );
    not_an_administrator(&groups_of_the_node(&this, &member), "after invite");

    this.remove();

    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
    assert!(this.running(), "the node still runs");
    assert_eq!(this.dns(), "off\n", "`noos dns` is still off");

    this.setup();

    this.until_dns_first_line(&format!("on, answering on {SERVER}"));
    assert_eq!(
        run_on(&this, &member, &["whoami"]).trim(),
        user,
        "the node runs as this user"
    );
    not_an_administrator(&groups_of_the_node(&this, &member), "after setup");

    this.remove();

    assert_eq!(Snapshot::take(), machine.before, "the device is as it was");
    assert_eq!(this.dns(), "off\n");
}
