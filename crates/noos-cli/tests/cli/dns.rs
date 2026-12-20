use std::{
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use noos_node::NodeId;
use tempfile::TempDir;

use crate::common::{Inviter, LocalNode, Noos, node_id, node_running};
use crate::dns_lookups::{answer_on_a_port_of_its_own, dns_at, dns_port};
use crate::services::{Member, listing as services_listing, until_services};
use crate::tcp::{echoes, free_port, has_ipv6, read_to_close};

const DNS_VAR: &str = "NOOS_TEST_DNS_ADDRESSES";

const DEFAULT_FIRST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

#[cfg(not(target_os = "macos"))]
const FIRST: Ipv4Addr = DEFAULT_FIRST;
#[cfg(target_os = "macos")]
const FIRST: Ipv4Addr = Ipv4Addr::LOCALHOST;

#[cfg(not(target_os = "macos"))]
const BACKEND_HOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
#[cfg(target_os = "macos")]
const BACKEND_HOST: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

const WAIT: Duration = Duration::from_secs(10);

fn nth(k: u32) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(FIRST) + k)
}

fn at(k: u32, port: u16) -> SocketAddr {
    SocketAddr::from((nth(k), port))
}

fn exists(address: Ipv4Addr) -> bool {
    TcpListener::bind((address, 0)).is_ok()
}

fn tcp(port: u16) -> String {
    match BACKEND_HOST {
        IpAddr::V4(host) => format!("tcp:{host}:{port}"),
        IpAddr::V6(host) => format!("tcp:[{host}]:{port}"),
    }
}

struct Backend {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Backend {
    fn serve(label: &'static str) -> Self {
        let port = free_port();
        let addr = SocketAddr::new(BACKEND_HOST, port);
        let deadline = Instant::now() + Duration::from_secs(2);
        let listener = loop {
            match TcpListener::bind(addr) {
                Ok(listener) => break listener,
                Err(err)
                    if err.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("bind {addr}: {err}"),
            }
        };
        listener
            .set_nonblocking(true)
            .expect("a listener that can be stopped");
        let stop = Arc::new(AtomicBool::new(false));

        let stopping = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).expect("a blocking stream");
                        thread::spawn(move || {
                            let mut writer = stream.try_clone().expect("clone the stream");
                            let mut reader = stream;
                            if writer.write_all(format!("{label}\n").as_bytes()).is_ok() {
                                let _ = std::io::copy(&mut reader, &mut writer);
                            }
                        });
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
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn connect(addr: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect_timeout(&addr, WAIT)
        .unwrap_or_else(|err| panic!("connect {addr}: {err}"));
    stream.set_read_timeout(Some(WAIT)).expect("a read timeout");
    stream
}

fn label(stream: &mut TcpStream) -> String {
    let mut line = Vec::new();
    let mut byte = [0];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => panic!("the connection closed before a label: {line:?}"),
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => line.push(byte[0]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => (),
            Err(err) => panic!("no label within {WAIT:?}: {err}"),
        }
    }
    String::from_utf8(line).expect("a UTF-8 label")
}

fn listens(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, WAIT).is_ok()
}

fn until_not_listening(addr: SocketAddr) {
    let deadline = Instant::now() + WAIT;
    while listens(addr) {
        assert!(
            Instant::now() < deadline,
            "something still listens at {addr}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn this_node() -> Noos {
    let mut run = Noos::new();
    run.env(DNS_VAR, FIRST.to_string());
    answer_on_a_port_of_its_own(&mut run);
    run
}

fn run(noos: &mut Noos, args: &[&str]) -> std::process::Output {
    noos.reset_args()
        .args(args)
        .output()
        .expect("run the noos binary")
}

fn stdout_of(noos: &mut Noos, args: &[&str]) -> String {
    let output = run(noos, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "`noos {}` failed: {stderr}",
        args.join(" ")
    );
    assert_eq!(stderr, "", "`noos {}` said something", args.join(" "));
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

fn quiet(noos: &mut Noos, args: &[&str]) {
    assert_eq!(
        stdout_of(noos, args),
        "",
        "`noos {}` printed",
        args.join(" ")
    );
}

fn dns(noos: &mut Noos) -> String {
    stdout_of(noos, &["dns"])
}

type Line<'a> = (&'a str, Ipv4Addr, u16, bool);

fn served(name: &str, k: u32, port: u16) -> Line<'_> {
    (name, nth(k), port, exists(nth(k)))
}

fn listing(server: &str, lines: &[Line]) -> String {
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

fn until_dns(noos: &mut Noos, expected: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let shown = dns(noos);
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

struct TwoNodes {
    run: Noos,
    _home: TempDir,
    inviter: Inviter,
}

impl TwoNodes {
    fn start() -> Self {
        let inviter = Inviter::spawn();
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut run = Noos::in_dir(&home);
        run.env(DNS_VAR, FIRST.to_string());
        answer_on_a_port_of_its_own(&mut run);
        quiet(&mut run, &["join", &inviter.invite().to_string()]);
        Self {
            run,
            _home: home,
            inviter,
        }
    }

    fn this(&self) -> NodeId {
        node_id(self.run.config())
    }
}

#[test]
fn dns_is_off_until_turned_on_and_starts_the_node() {
    let mut run = this_node();

    assert_eq!(dns(&mut run), "off\n");
    assert!(node_running(run.config()), "`noos dns` started the node");
}

#[test]
fn on_and_off_print_nothing_and_start_the_node() {
    let mut run = this_node();
    let server = dns_at(&run);

    quiet(&mut run, &["dns", "on"]);
    assert!(node_running(run.config()), "`noos dns on` started the node");
    until_dns(&mut run, &listing(&server, &[]));
    quiet(&mut run, &["dns", "on"]);
    assert_eq!(dns(&mut run), listing(&server, &[]));

    quiet(&mut run, &["stop"]);
    assert!(!node_running(run.config()));
    quiet(&mut run, &["dns", "off"]);
    assert!(
        node_running(run.config()),
        "`noos dns off` started the node"
    );
    assert_eq!(dns(&mut run), "off\n");
    quiet(&mut run, &["dns", "off"]);
    assert_eq!(dns(&mut run), "off\n");
}

#[test]
fn on_and_off_are_kept_across_restarts() {
    let backend = Backend::serve("this node");
    let mut run = this_node();
    let server = dns_at(&run);
    quiet(&mut run, &["expose", "web", &tcp(backend.port)]);
    quiet(&mut run, &["dns", "on"]);
    let expected = listing(&server, &[served("web", 0, backend.port)]);
    until_dns(&mut run, &expected);

    quiet(&mut run, &["stop"]);
    until_dns(&mut run, &expected);
    let mut stream = connect(at(0, backend.port));
    assert_eq!(label(&mut stream), "this node");
    echoes(&mut stream, b"after a restart");
    drop(stream);

    quiet(&mut run, &["dns", "off"]);
    quiet(&mut run, &["stop"]);
    assert_eq!(dns(&mut run), "off\n");
    assert!(
        !listens(at(0, backend.port)),
        "a node that was off listens after a restart"
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn dns_prints_each_name_with_its_address_and_port_padded() {
    let (web, long, db) = (free_port(), free_port(), free_port());
    let mut run = Noos::new();
    run.env(DNS_VAR, "127.77.0.254");
    let server = answer_on_a_port_of_its_own(&mut run);
    quiet(&mut run, &["expose", "web", &tcp(web)]);
    quiet(&mut run, &["expose", "a-much-longer-name", &tcp(long)]);
    quiet(&mut run, &["expose", "db", &tcp(db)]);
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("sock");
        quiet(
            &mut run,
            &["expose", "sock", path.to_str().expect("a UTF-8 path")],
        );
    }
    quiet(&mut run, &["dns", "on"]);

    until_dns(
        &mut run,
        &format!(
            "on, answering on {server}\n\
             a-much-longer-name  127.77.0.255:{long}  listening\n\
             db                  127.77.1.0:{db}    listening\n\
             web                 127.77.0.254:{web}  listening\n"
        ),
    );
}

#[test]
fn the_first_address_is_127_77_0_1() {
    for empty in [false, true] {
        let port = free_port();
        let mut run = Noos::new();
        if empty {
            run.env(DNS_VAR, "");
        }
        let server = answer_on_a_port_of_its_own(&mut run);
        quiet(&mut run, &["expose", "web", &tcp(port)]);
        quiet(&mut run, &["dns", "on"]);

        until_dns(
            &mut run,
            &listing(
                &server,
                &[("web", DEFAULT_FIRST, port, exists(DEFAULT_FIRST))],
            ),
        );
    }
}

#[test]
fn addresses_count_through_every_address_from_the_test_variable() {
    let (a, b, c) = (free_port(), free_port(), free_port());
    let mut run = Noos::new();
    run.env(DNS_VAR, "127.77.0.254");
    let server = answer_on_a_port_of_its_own(&mut run);
    quiet(&mut run, &["expose", "a", &tcp(a)]);
    quiet(&mut run, &["expose", "b", &tcp(b)]);
    quiet(&mut run, &["expose", "c", &tcp(c)]);
    quiet(&mut run, &["dns", "on"]);

    let line = |name, address: Ipv4Addr, port| (name, address, port, exists(address));
    until_dns(
        &mut run,
        &listing(
            &server,
            &[
                line("a", Ipv4Addr::new(127, 77, 0, 254), a),
                line("b", Ipv4Addr::new(127, 77, 0, 255), b),
                line("c", Ipv4Addr::new(127, 77, 1, 0), c),
            ],
        ),
    );
}

#[test]
fn names_take_addresses_in_the_order_the_node_learns_them() {
    let (zeta, alpha, mid) = (free_port(), free_port(), free_port());
    let mut run = this_node();
    let server = dns_at(&run);
    quiet(&mut run, &["expose", "zeta", &tcp(zeta)]);
    quiet(&mut run, &["expose", "alpha", &tcp(alpha)]);
    quiet(&mut run, &["dns", "on"]);
    until_dns(
        &mut run,
        &listing(
            &server,
            &[served("alpha", 1, alpha), served("zeta", 0, zeta)],
        ),
    );

    quiet(&mut run, &["dns", "off"]);
    quiet(&mut run, &["expose", "mid", &tcp(mid)]);
    quiet(&mut run, &["dns", "on"]);
    until_dns(
        &mut run,
        &listing(
            &server,
            &[
                served("alpha", 1, alpha),
                served("mid", 2, mid),
                served("zeta", 0, zeta),
            ],
        ),
    );
}

#[test]
fn a_name_with_no_port_takes_an_address_and_has_no_line() {
    let mut nodes = TwoNodes::start();
    let server = dns_at(&nodes.run);
    let old = Member::join_with(&nodes.inviter, |config| {
        config.withhold(noos_node::Shared::ExposureTimes);
    });
    old.node.expose_tcp("old", &tcp(free_port()));
    until_services(
        &mut nodes.run,
        &services_listing(&[("old", None, &[old.id()])]),
    );

    let web = free_port();
    quiet(&mut nodes.run, &["expose", "web", &tcp(web)]);
    quiet(&mut nodes.run, &["dns", "on"]);
    until_dns(&mut nodes.run, &listing(&server, &[served("web", 1, web)]));

    let newer = free_port();
    nodes.inviter.node().expose_tcp("old", &tcp(newer));
    until_dns(
        &mut nodes.run,
        &listing(&server, &[served("old", 0, newer), served("web", 1, web)]),
    );
}

#[test]
fn a_name_keeps_its_address_while_unexposed_and_across_restarts() {
    let (web, api, db) = (free_port(), free_port(), free_port());
    let mut run = this_node();
    let server = dns_at(&run);
    quiet(&mut run, &["expose", "web", &tcp(web)]);
    quiet(&mut run, &["expose", "api", &tcp(api)]);
    quiet(&mut run, &["dns", "on"]);
    until_dns(
        &mut run,
        &listing(&server, &[served("api", 1, api), served("web", 0, web)]),
    );

    quiet(&mut run, &["unexpose", "web"]);
    until_dns(&mut run, &listing(&server, &[served("api", 1, api)]));
    quiet(&mut run, &["expose", "db", &tcp(db)]);
    let without_web = listing(&server, &[served("api", 1, api), served("db", 2, db)]);
    until_dns(&mut run, &without_web);

    quiet(&mut run, &["stop"]);
    until_dns(&mut run, &without_web);
    quiet(&mut run, &["expose", "web", &tcp(web)]);
    until_dns(
        &mut run,
        &listing(
            &server,
            &[
                served("api", 1, api),
                served("db", 2, db),
                served("web", 0, web),
            ],
        ),
    );
}

#[test]
fn connections_go_to_the_node_that_exposes_the_name_and_follow_its_port() {
    let mut nodes = TwoNodes::start();
    let server = dns_at(&nodes.run);
    let this = nodes.this();
    let member = nodes.inviter.id();
    quiet(&mut nodes.run, &["dns", "on"]);

    let theirs = Backend::serve("member");
    nodes.inviter.node().expose_tcp("web", &tcp(theirs.port));
    until_services(
        &mut nodes.run,
        &services_listing(&[("web", Some(theirs.port), &[member])]),
    );
    until_dns(
        &mut nodes.run,
        &listing(&server, &[served("web", 0, theirs.port)]),
    );

    let mut first = connect(at(0, theirs.port));
    assert_eq!(label(&mut first), "member");
    echoes(&mut first, b"hello");
    let mut second = connect(at(0, theirs.port));
    assert_eq!(label(&mut second), "member");
    echoes(&mut second, b"second");
    echoes(&mut first, b"first again");
    drop(second);

    let ours = Backend::serve("this node");
    quiet(&mut nodes.run, &["expose", "web", &tcp(ours.port)]);
    until_services(
        &mut nodes.run,
        &services_listing(&[("web", Some(ours.port), &[this])]),
    );
    until_dns(
        &mut nodes.run,
        &listing(&server, &[served("web", 0, ours.port)]),
    );
    until_not_listening(at(0, theirs.port));

    let mut new = connect(at(0, ours.port));
    assert_eq!(label(&mut new), "this node");
    echoes(&mut new, b"new port");
    echoes(&mut first, b"still open");
}

#[test]
fn this_nodes_own_names_are_served_outside_a_network() {
    let backend = Backend::serve("this node");
    let mut run = this_node();
    let server = dns_at(&run);
    quiet(&mut run, &["expose", "web", &tcp(backend.port)]);
    quiet(&mut run, &["dns", "on"]);
    until_dns(
        &mut run,
        &listing(&server, &[served("web", 0, backend.port)]),
    );

    let mut stream = connect(at(0, backend.port));
    assert_eq!(label(&mut stream), "this node");
    echoes(&mut stream, b"to myself");
}

#[test]
fn a_connection_no_node_accepts_is_closed_without_any_bytes() {
    let port = free_port();
    let mut run = this_node();
    let server = dns_at(&run);
    quiet(&mut run, &["expose", "web", &tcp(port)]);
    quiet(&mut run, &["dns", "on"]);
    let expected = listing(&server, &[served("web", 0, port)]);
    until_dns(&mut run, &expected);

    for _ in 0..2 {
        let mut stream = connect(at(0, port));
        assert_eq!(read_to_close(&mut stream), b"", "closed without any bytes");
    }
    assert_eq!(dns(&mut run), expected);
}

#[test]
fn a_connection_for_a_node_that_cannot_be_reached_is_closed_without_any_bytes() {
    let port = dns_port();
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let node = LocalNode::in_dir_with(&home, |config| {
        config.ping_limit = Duration::from_secs(2);
        config.dns_addresses = FIRST;
        config.dns_address = format!("127.0.0.1:{port}").parse().expect("a DNS address");
    });
    node.join(&inviter);
    let mut run = Noos::in_dir(&home);
    let server = format!("127.0.0.1:{port}");
    let member = Member::join(&inviter);
    let backend = Backend::serve("member");
    member.node.expose_tcp("web", &tcp(backend.port));
    let gone = member.id();
    until_services(
        &mut run,
        &services_listing(&[("web", Some(backend.port), &[gone])]),
    );
    quiet(&mut run, &["dns", "on"]);
    until_dns(
        &mut run,
        &listing(&server, &[served("web", 0, backend.port)]),
    );

    drop(member);

    let mut stream = connect(at(0, backend.port));
    assert_eq!(read_to_close(&mut stream), b"", "closed without any bytes");
}

#[test]
fn unexposing_a_name_stops_listening_and_open_connections_stay_open() {
    let backend = Backend::serve("this node");
    let mut run = this_node();
    let server = dns_at(&run);
    quiet(&mut run, &["expose", "web", &tcp(backend.port)]);
    quiet(&mut run, &["dns", "on"]);
    until_dns(
        &mut run,
        &listing(&server, &[served("web", 0, backend.port)]),
    );
    let mut open = connect(at(0, backend.port));
    assert_eq!(label(&mut open), "this node");

    quiet(&mut run, &["unexpose", "web"]);
    until_dns(&mut run, &listing(&server, &[]));
    until_not_listening(at(0, backend.port));

    echoes(&mut open, b"still open");
}

#[test]
fn dns_off_stops_listening_and_open_connections_stay_open() {
    let backend = Backend::serve("this node");
    let mut run = this_node();
    let server = dns_at(&run);
    quiet(&mut run, &["expose", "web", &tcp(backend.port)]);
    quiet(&mut run, &["dns", "on"]);
    until_dns(
        &mut run,
        &listing(&server, &[served("web", 0, backend.port)]),
    );
    let mut open = connect(at(0, backend.port));
    assert_eq!(label(&mut open), "this node");

    quiet(&mut run, &["dns", "off"]);
    assert_eq!(dns(&mut run), "off\n");
    until_not_listening(at(0, backend.port));

    echoes(&mut open, b"still open");
}

#[test]
fn a_port_in_use_shows_not_listening_until_it_is_free() {
    let backend = Backend::serve("this node");
    let taken = TcpListener::bind(at(0, backend.port)).expect("take the name's address and port");
    let mut run = this_node();
    let server = dns_at(&run);
    quiet(&mut run, &["expose", "web", &tcp(backend.port)]);
    quiet(&mut run, &["dns", "on"]);

    until_dns(
        &mut run,
        &listing(&server, &[("web", FIRST, backend.port, false)]),
    );

    drop(taken);
    until_dns(
        &mut run,
        &listing(&server, &[("web", FIRST, backend.port, true)]),
    );
    let mut stream = connect(at(0, backend.port));
    assert_eq!(label(&mut stream), "this node");
    echoes(&mut stream, b"now it's free");
}

#[test]
fn the_node_listens_only_on_the_names_own_address() {
    let port = free_port();
    let mut run = this_node();
    let server = dns_at(&run);
    quiet(&mut run, &["expose", "web", &tcp(port)]);
    quiet(&mut run, &["dns", "on"]);
    until_dns(&mut run, &listing(&server, &[served("web", 0, port)]));
    assert!(
        listens(at(0, port)),
        "the node listens at the name's address"
    );

    let mut others: Vec<SocketAddr> = Vec::new();
    if FIRST != Ipv4Addr::LOCALHOST {
        others.push(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
    }
    if exists(nth(1)) {
        others.push(at(1, port));
    }
    if has_ipv6() {
        others.push(SocketAddr::from((Ipv6Addr::LOCALHOST, port)));
    }
    for addr in others {
        assert!(!listens(addr), "the node listens at {addr}");
    }
}

#[test]
fn an_invalid_test_variable_is_refused() {
    for value in [
        "localhost",
        "10.0.0.1",
        "0.0.0.0",
        "127.0.0",
        "::1",
        "127.0.0.1:80",
        " 127.0.0.1",
    ] {
        for args in [&["start"][..], &["dns"], &["dns", "on"]] {
            let mut run = Noos::new();
            run.env(DNS_VAR, value);
            let output = run.args(args).output().expect("run noos");

            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "`noos {args:?}`: {stderr}");
            assert_eq!(
                stderr,
                format!(
                    "noos: NOOS_TEST_DNS_ADDRESSES is '{value}'; it takes an IPv4 loopback \
                     address such as 127.77.0.1\n"
                ),
                "`noos {args:?}`"
            );
            assert!(output.stdout.is_empty(), "`noos {args:?}` printed");
            assert!(
                !node_running(run.config()),
                "`noos {args:?}` started a node"
            );
        }
    }
}
