#[cfg(windows)]
use noos_node::{Client, Config};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU16, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

pub const WAIT: Duration = Duration::from_secs(10);

#[cfg(unix)]
pub const ATTEMPT: Duration = Duration::from_secs(2);

pub const FIRST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

pub fn needs_rights(action: &str) -> String {
    format!("noos: noos dns {action} needs administrator rights\n")
}

pub fn on_ci() -> bool {
    std::env::var_os("CI").is_some_and(|value| !value.is_empty())
}

pub fn run(program: &str, args: &[&str]) -> (bool, String) {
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

pub fn at(address: Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr::from((address, port))
}

pub fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    const FIRST_PORT: u16 = 20_000;
    const COUNT: u16 = 12_000;

    let start = u16::try_from(std::process::id() & u32::from(u16::MAX)).expect("16 bits") % COUNT;
    loop {
        let port = FIRST_PORT + (start + NEXT.fetch_add(1, Ordering::SeqCst)) % COUNT;
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
            && UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
        {
            return port;
        }
    }
}

#[cfg(unix)]
pub fn sudo(args: &[&str]) -> (bool, String) {
    let mut all = vec!["-n"];
    all.extend_from_slice(args);
    run("sudo", &all)
}

#[cfg(unix)]
pub fn curl(url: &str) -> Option<String> {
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

#[cfg(unix)]
#[track_caller]
pub fn until_curl(url: &str, label: &str) {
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

#[cfg(unix)]
pub fn get(addr: SocketAddr) -> Result<String, String> {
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

#[cfg(unix)]
#[track_caller]
pub fn until_answered(addr: SocketAddr, label: &str) {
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

#[cfg(unix)]
#[track_caller]
pub fn closed_without_any_bytes(addr: SocketAddr) {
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

#[cfg(unix)]
#[track_caller]
pub fn unreachable(addr: SocketAddr) {
    assert!(
        TcpStream::connect_timeout(&addr, ATTEMPT).is_err(),
        "a connection to {addr} is made"
    );
}

#[cfg(unix)]
#[track_caller]
pub fn interrupted_at_the_prompt(node: &Node, sudo: &SudoStub, args: &[&str], stderr: &str) {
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

#[cfg(unix)]
#[track_caller]
pub fn fails_to_start_the_node(node: &Node, args: &[&str], then: &str) {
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

#[cfg(unix)]
#[track_caller]
pub fn break_the_node(node: &Node) -> impl FnOnce() {
    let record = node.noos_home().join("network.json");
    let saved = std::fs::read(&record).expect("read the network record");
    std::fs::write(&record, "not a record").expect("break the network record");
    move || std::fs::write(&record, saved).expect("put the network record back")
}

pub fn answer_http(mut stream: TcpStream, label: &str) {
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

#[cfg(target_os = "linux")]
pub fn answer_ssh(mut stream: TcpStream, label: &str) {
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

#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
pub enum Refusal {
    WrongPassword,
    Cancelled,
    AtThePrompt,
}

#[cfg(unix)]
pub struct SudoStub {
    dir: TempDir,
}

#[cfg(unix)]
impl SudoStub {
    pub fn new(refusal: Refusal) -> Self {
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

    pub fn put_on(&self, node: &mut Node) {
        let path = std::env::join_paths(std::iter::once(self.dir.path().to_path_buf()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .expect("a PATH");
        node.env("PATH", &path.to_string_lossy());
    }

    pub fn ran(&self) -> bool {
        self.dir.path().join("runs").exists()
    }
}

pub struct Node {
    pub home: TempDir,
    envs: Vec<(String, String)>,
    pub exe: PathBuf,
    pub files: Option<u32>,
    pub umask: Option<u32>,
}

impl Node {
    #[cfg(unix)]
    pub fn new() -> Self {
        let mut node = Self::plain();
        node.answer_on(free_port());
        node
    }

    #[cfg(windows)]
    pub fn new() -> Self {
        Self::plain()
    }

    #[cfg(windows)]
    pub fn member() -> Self {
        let mut node = Self::plain();
        node.answer_on(free_port());
        node
    }

    fn plain() -> Self {
        Self {
            home: tempfile::tempdir().expect("a NOOS_HOME"),
            envs: Vec::new(),
            exe: PathBuf::from(env!("CARGO_BIN_EXE_noos")),
            files: None,
            umask: None,
        }
    }

    pub fn answer_on(&mut self, port: u16) {
        self.env("NOOS_DNS_ADDRESS", &format!("127.0.0.1:{port}"));
    }

    pub fn env(&mut self, key: &str, value: &str) {
        self.envs.retain(|(set, _)| set != key);
        self.envs.push((key.to_owned(), value.to_owned()));
    }

    #[cfg(windows)]
    pub fn unset(&mut self, key: &str) {
        self.envs.retain(|(set, _)| set != key);
    }

    #[cfg(unix)]
    pub fn server(&self) -> String {
        self.envs
            .iter()
            .find(|(key, _)| key == "NOOS_DNS_ADDRESS")
            .map(|(_, value)| value.clone())
            .expect("a NOOS_DNS_ADDRESS")
    }

    #[cfg(unix)]
    pub fn dns_port(&self) -> u16 {
        self.server()
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse().ok())
            .expect("a port")
    }

    pub fn command(&self, args: &[&str]) -> Command {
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
            .env_remove("NOOS_TEST_DNS_SETUP_SYSTEM")
            .env_remove("NOOS_TEST_DNS_SETUP_FAIL")
            .stdin(Stdio::null());
        for (key, value) in &self.envs {
            command.env(key, value);
        }
        command
    }

    pub fn noos_home(&self) -> PathBuf {
        self.home.path().join("noos")
    }

    #[cfg(windows)]
    pub fn config(&self) -> Config {
        let home = self.noos_home().display().to_string();
        Config::from_vars(|name| (name == "NOOS_HOME").then(|| home.clone()))
            .expect("a config for the node")
    }

    #[cfg(windows)]
    pub fn running(&self) -> bool {
        let config = self.config();
        block_on(Client::connect(&config)).is_ok()
    }

    #[cfg(windows)]
    pub fn id(&self) -> String {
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

    pub fn output(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run the noos binary")
    }

    #[track_caller]
    pub fn stdout_of(&self, args: &[&str]) -> String {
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
    pub fn quiet(&self, args: &[&str]) {
        assert_eq!(
            self.stdout_of(args),
            "",
            "`noos {}` printed",
            args.join(" ")
        );
    }

    #[track_caller]
    pub fn fails(&self, args: &[&str], stderr: &str) {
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

    pub fn dns(&self) -> String {
        self.stdout_of(&["dns"])
    }

    #[track_caller]
    pub fn until_dns(&self, expected: &str) {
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
    pub fn until_dns_first_line(&self, expected: &str) -> String {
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

    pub fn invite(&self, member: &Node) {
        let code = self.stdout_of(&["invite"]);
        member.quiet(&["join", code.trim()]);
    }

    #[track_caller]
    pub fn setup(&self) {
        self.quiet(&["dns", "setup"]);
    }

    #[cfg(windows)]
    #[track_caller]
    pub fn remove(&self) {
        self.quiet(&["dns", "remove"]);
    }

    pub fn stop(&self) {
        let _ = self.output(&["stop"]);
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(future)
}

pub fn listing(server: &str, lines: &[(&str, Ipv4Addr, u16, bool)]) -> String {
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

pub struct Network {
    pub this: Node,
    pub member: Node,
}

impl Network {
    pub fn start() -> Self {
        #[cfg(windows)]
        {
            let this = Node::new();
            let member = Node::member();
            this.invite(&member);
            this.quiet(&["net", "name", "reno"]);
            Self { this, member }
        }
        #[cfg(unix)]
        {
            Self::start_with(|_| ())
        }
    }

    #[cfg(unix)]
    pub fn start_with(change: impl FnOnce(&mut Node)) -> Self {
        let mut this = Node::new();
        change(&mut this);
        let member = Node::new();
        this.invite(&member);
        this.quiet(&["net", "name", "reno"]);
        Self { this, member }
    }
}

pub struct Http {
    pub port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Http {
    #[cfg(unix)]
    pub fn serve(label: &'static str) -> Self {
        Self::serve_on(free_port(), label)
    }

    pub fn serve_on(port: u16, label: &'static str) -> Self {
        Self::serve_with(port, answer_http, label)
    }

    pub fn serve_with(port: u16, answer: fn(TcpStream, &str), label: &'static str) -> Self {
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

    pub fn tcp(&self) -> String {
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

pub static MACHINE: Mutex<()> = Mutex::new(());

pub fn machine_lock() -> MutexGuard<'static, ()> {
    MACHINE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Machine<D: Device> {
    pub before: D,
    _held: MutexGuard<'static, ()>,
}

impl<D: Device> Machine<D> {
    pub fn keep(before: D, held: MutexGuard<'static, ()>) -> Self {
        Self {
            before,
            _held: held,
        }
    }
}

impl<D: Device> Drop for Machine<D> {
    fn drop(&mut self) {
        self.before.restore();
    }
}

pub trait Device: Sized + PartialEq + std::fmt::Debug {
    fn take() -> Self;
    fn restore(&self);
    fn machine() -> Option<Machine<Self>>;
}

#[cfg(unix)]
pub fn reaches_a_service_on_this_node<D: Device>(checked: impl Fn()) {
    let Some(_machine) = D::machine() else {
        return;
    };
    let (_net, server, _expected) = next_is_set_up("next on this node");
    crate::until_looked_up("next.reno.noos", FIRST);
    checked();
    until_curl("http://next.reno.noos/", "next on this node");
    until_curl(
        &format!("http://next.reno.noos:{}/", server.port),
        "next on this node",
    );
    for port in crate::other_ports() {
        until_curl(
            &format!("http://next.reno.noos:{port}/"),
            "next on this node",
        );
    }
}

#[cfg(unix)]
pub fn reaches_a_service_on_a_member<D: Device>() {
    let Some(_machine) = D::machine() else {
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
    crate::until_looked_up("web.reno.noos", FIRST);
    until_curl("http://web.reno.noos/", "web on a member");
    until_curl(
        &format!("http://web.reno.noos:{}/", web.port),
        "web on a member",
    );
    for port in crate::other_ports() {
        until_curl(&format!("http://web.reno.noos:{port}/"), "web on a member");
    }
}

#[cfg(unix)]
pub fn each_address_goes_to_its_own_service<D: Device>(a_listening: bool) {
    let Some(_machine) = D::machine() else {
        return;
    };
    let net = Network::start();
    let (a, b) = (Http::serve("a on this node"), Http::serve("b on a member"));
    net.this.quiet(&["expose", "a", &a.tcp()]);
    net.this.quiet(&["dns", "on"]);
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("a", FIRST, a.port, a_listening)],
    ));
    net.member.quiet(&["expose", "b", &b.tcp()]);
    net.this.setup();
    let second = Ipv4Addr::new(127, 77, 0, 2);
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("a", FIRST, a.port, true), ("b", second, b.port, true)],
    ));

    for port in [a.port, b.port].into_iter().chain(crate::other_ports()) {
        until_answered(at(FIRST, port), "a on this node");
        until_answered(at(second, port), "b on a member");
    }
}

#[cfg(unix)]
pub fn a_connection_no_node_accepts_is_closed_without_any_bytes<D: Device>(extra: impl Fn(u16)) {
    let Some(_machine) = D::machine() else {
        return;
    };
    let net = Network::start();
    let port = free_port();
    net.this
        .quiet(&["expose", "down", &format!("tcp:127.0.0.1:{port}")]);
    net.this.setup();
    net.this
        .until_dns(&listing(&net.this.server(), &[("down", FIRST, port, true)]));

    for other in [port].into_iter().chain(crate::other_ports()) {
        closed_without_any_bytes(at(FIRST, other));
        unreachable(at(Ipv4Addr::new(127, 77, 0, 200), other));
        extra(other);
    }
}

#[cfg(unix)]
pub fn while_the_node_cannot_answer_points_lookups_there_all_the_same<D: Device>(
    resolver_checked: impl Fn(u16),
) {
    let Some(_machine) = D::machine() else {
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
    resolver_checked(held);

    drop((tcp, udp));
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("held", FIRST, busy.port, true)],
    ));
    crate::until_looked_up("held.reno.noos", FIRST);
    until_curl("http://held.reno.noos/", "answered while held");
}

#[cfg(unix)]
pub fn setup_without_administrator_rights_changes_nothing<D: Device>(unchanged: &str) {
    let Some(machine) = D::machine() else {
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
        assert_eq!(D::take(), machine.before, "{refusal:?}: {unchanged}");
    }
}

#[cfg(unix)]
pub fn ctrl_c_at_the_prompt_is_a_refusal<D: Device>(unchanged: &str, still_set_up: &str) {
    let Some(machine) = D::machine() else {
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
    assert_eq!(D::take(), machine.before, "{unchanged}");

    let set_up = Network::start();
    let kept = Http::serve("still set up");
    set_up.this.quiet(&["expose", "kept", &kept.tcp()]);
    set_up.this.setup();
    let expected = listing(&set_up.this.server(), &[("kept", FIRST, kept.port, true)]);
    set_up.this.until_dns(&expected);
    let before = D::take();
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
    assert_eq!(D::take(), before, "{still_set_up}");
}

#[cfg(unix)]
pub fn setup_with_a_restrictive_umask_reaches_a_service<D: Device>(prepare: impl Fn()) {
    let Some(_machine) = D::machine() else {
        return;
    };
    prepare();
    let net = Network::start_with(|node| node.umask = Some(0o077));
    let server = Http::serve("private by default");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    for port in [server.port].into_iter().chain(crate::other_ports()) {
        until_curl(
            &format!("http://next.reno.noos:{port}/"),
            "private by default",
        );
    }
}

#[cfg(unix)]
pub fn a_listener_takes_a_connection(address: Ipv4Addr) {
    let listener = TcpListener::bind((address, 0)).expect("a listener");
    let addr = listener.local_addr().expect("its address");
    let _client = TcpStream::connect_timeout(&addr, WAIT).expect("connect to the listener");
    listener
        .accept()
        .expect("the listener takes the connection");
}

#[cfg(unix)]
pub fn next_at_every_port(server: &Http, label: &str) {
    for port in [server.port].into_iter().chain(crate::other_ports()) {
        until_curl(&format!("http://next.reno.noos:{port}/"), label);
    }
}

#[cfg(unix)]
pub fn next_is_set_up(label: &'static str) -> (Network, Http, String) {
    let net = Network::start();
    let server = Http::serve(label);
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    let expected = listing(&net.this.server(), &[("next", FIRST, server.port, true)]);
    net.this.until_dns(&expected);
    (net, server, expected)
}

#[cfg(unix)]
pub fn next_served(url: &str) -> (Network, Http) {
    let net = Network::start();
    let server = Http::serve("next");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    net.this.setup();

    until_curl(url, "next");
    (net, server)
}

#[cfg(unix)]
pub fn alone_is_set_up() -> (Network, Http, Http) {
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
    (net, server, other)
}

#[cfg(unix)]
pub fn gone_exposed<D: Device>() -> Option<(Network, Http, Machine<D>)> {
    let machine = D::machine()?;
    let net = Network::start();
    let gone = Http::serve("before the remove");
    net.this.quiet(&["expose", "gone", &gone.tcp()]);
    Some((net, gone, machine))
}

#[cfg(unix)]
pub fn kept_running<D: Device>(label: &'static str) -> Option<(Network, Http, Machine<D>)> {
    let machine = D::machine()?;
    let copy = tempfile::tempdir().expect("a folder for a copy of noos");
    let exe = copy.path().join("noos");
    std::fs::copy(env!("CARGO_BIN_EXE_noos"), &exe).expect("copy noos");
    let mut net = Network::start_with(|node| node.exe.clone_from(&exe));
    let server = Http::serve(label);
    net.this.quiet(&["expose", "kept", &server.tcp()]);

    net.this.setup();

    std::fs::remove_file(&exe).expect("remove the copy of noos");
    net.this.exe = PathBuf::from(env!("CARGO_BIN_EXE_noos"));
    Some((net, server, machine))
}

pub fn next_at_3000<D: Device>() -> Option<(Network, Http, Machine<D>)> {
    let machine = D::machine()?;
    let net = Network::start();
    let server = Http::serve_on(3000, "next at 3000");
    net.member.quiet(&["expose", "next", "tcp:127.0.0.1:3000"]);

    net.this.setup();

    Some((net, server, machine))
}

#[cfg(unix)]
pub fn remove_when_no_setup_was_done_changes_nothing<D: Device>(unchanged: &str) {
    let Some(machine) = D::machine() else {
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
    assert_eq!(D::take(), machine.before, "{unchanged}");
}

#[cfg(unix)]
pub fn remove_without_administrator_rights_changes_nothing<D: Device>(
    still_set_up: &str,
    fresh: bool,
    clean: impl Fn(&D),
) {
    let Some(machine) = D::machine() else {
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
        let set_up = D::take();
        let sudo = SudoStub::new(refusal);
        sudo.put_on(&mut net.this);

        net.this.fails(&["dns", "remove"], &needs_rights("remove"));

        assert!(sudo.ran(), "{refusal:?}: `noos dns remove` asked sudo");
        assert_eq!(net.this.dns(), expected, "{refusal:?}");
        assert_eq!(D::take(), set_up, "{refusal:?}: {still_set_up}");
        until_curl("http://kept.reno.noos:8080/", "still set up");

        if fresh {
            a_fresh_remove_starts_no_node(refusal, &set_up, still_set_up);
        }

        clean(&machine.before);
    }
}

#[cfg(unix)]
pub fn a_failing_step_says_what_is_left<D: Device>(
    step: &str,
    device: &str,
    after_remove: impl Fn(&Node),
) {
    let Some(machine) = D::machine() else {
        return;
    };
    let mut net = Network::start();
    let server = Http::serve("half set up");
    net.this.quiet(&["expose", "next", &server.tcp()]);
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", step);

    net.this.fails(
        &["dns", "setup"],
        &format!(
            "noos: the {step} step failed, as NOOS_TEST_DNS_SETUP_FAIL asks; this {device} is \
             left partly set up; run `noos dns remove` to undo it\n"
        ),
    );

    assert_eq!(net.this.dns(), "off\n");
    net.this.env("NOOS_TEST_DNS_SETUP_FAIL", "");
    net.this.quiet(&["dns", "remove"]);
    after_remove(&net.this);
    assert_eq!(D::take(), machine.before, "the {device} is as it was");
}

#[cfg(unix)]
pub fn setup_whose_node_cannot_start<D: Device>(device: &str, checked: impl Fn()) {
    let Some(_machine) = D::machine() else {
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
        &format!(
            "this {device} is set up, but noos dns isn't on; run `noos dns setup` again once the \
             node starts, or `noos dns remove` to undo the setup"
        ),
    );
    checked();

    put_back();
    net.this.setup();
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    until_curl("http://next.reno.noos/", "after a retry");
}

#[cfg(unix)]
pub fn remove_whose_node_cannot_start<D: Device>(device: &str, checked: impl Fn()) {
    let Some(machine) = D::machine() else {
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
        &format!(
            "this {device}'s setup is undone, but noos dns may still be on; run `noos dns remove` \
             again once the node starts"
        ),
    );
    checked();

    put_back();
    net.this.quiet(&["dns", "remove"]);
    assert_eq!(net.this.dns(), "off\n");
    assert_eq!(D::take(), machine.before, "the {device} is as it was");
}

#[cfg(unix)]
pub fn listeners_reach_only_their_own_services() -> Network {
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
        next_at_every_port(&server, "not theirs");
    }
    net
}

#[cfg(unix)]
pub fn first_is_served_twice<D: Device>() -> Option<(Network, Http, Machine<D>)> {
    let machine = D::machine()?;
    let net = Network::start();
    let first = Http::serve("before the restart");
    net.this.quiet(&["expose", "first", &first.tcp()]);
    net.this.setup();
    net.this.setup();
    Some((net, first, machine))
}

#[cfg(unix)]
pub fn a_fresh_remove_starts_no_node<D: Device>(refusal: Refusal, set_up: &D, still_set_up: &str) {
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
    assert_eq!(D::take(), *set_up, "{refusal:?}: {still_set_up}");
}

#[cfg(unix)]
pub fn next_at_3000_is_listed(this: &Node) {
    this.until_dns(&listing(&this.server(), &[("next", FIRST, 3000, true)]));
}
