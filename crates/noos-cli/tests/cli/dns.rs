//! `noos dns`: every service in the network served on a loopback address of its own on this
//! device, at the service's port, while it is on.
//!
//! This node is the `noos` binary's; the members are nodes inside the test ([`Inviter`],
//! [`Member`]). Every address is a TCP address, so the tests run on Windows too.
//!
//! The node counts the addresses up from [`FIRST`], which each test gives it in
//! `NOOS_TEST_DNS_ADDRESSES`: `127.77.0.1`, the address it counts up from without the variable, on
//! Linux and Windows, where every `127.x.x.x` address exists; and `127.0.0.1` on macOS, which has no
//! other loopback address until more are added. An address this device doesn't have is shown `not
//! listening`, so what a test expects for each line is whether the test itself can listen on that
//! address ([`exists`]).
//!
//! Each node answers DNS queries on `127.0.0.1` at a port of its own, in `NOOS_DNS_ADDRESS`
//! ([`dns_port`]), so no two tests' nodes take the same one; `noos dns`'s first line names it
//! ([`listing`]). The lookups themselves are `dns_lookups.rs`'s.
//!
//! The servers behind the names ([`Backend`]) listen on `127.0.0.1`, but on macOS on `[::1]`, so
//! that they don't hold the address and port the node serves the name on there.
//!
//! Choices the issue leaves open, made here:
//!
//! - every name the node learns takes an address, in the order it learns it, whether DNS is on or
//!   off and whether the name has a port; a name with no port, a Unix socket's, has no line;
//! - `noos dns` starts the node when none is running, like `noos services`;
//! - `NOOS_TEST_DNS_ADDRESSES` that isn't an IPv4 loopback address stops the node from starting, in
//!   the words of the other test variables.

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

/// The variable that names the address the node counts up from, for tests.
const DNS_VAR: &str = "NOOS_TEST_DNS_ADDRESSES";

/// The address the node counts up from without [`DNS_VAR`].
const DEFAULT_FIRST: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 1);

/// The address the tests count up from: see the module's documentation.
#[cfg(not(target_os = "macos"))]
const FIRST: Ipv4Addr = DEFAULT_FIRST;
#[cfg(target_os = "macos")]
const FIRST: Ipv4Addr = Ipv4Addr::LOCALHOST;

/// The host the servers behind the names listen on: see the module's documentation.
#[cfg(not(target_os = "macos"))]
const BACKEND_HOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
#[cfg(target_os = "macos")]
const BACKEND_HOST: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

/// How long a test waits for something the node does within 10 seconds, and for bytes to arrive.
const WAIT: Duration = Duration::from_secs(10);

/// The `k`th address from [`FIRST`], counting from 0.
fn nth(k: u32) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(FIRST) + k)
}

/// `nth(k)`:`port`, where the node serves the `k`th name it learned.
fn at(k: u32, port: u16) -> SocketAddr {
    SocketAddr::from((nth(k), port))
}

/// Whether this device has `address`: whether anything can listen on it.
fn exists(address: Ipv4Addr) -> bool {
    TcpListener::bind((address, 0)).is_ok()
}

/// `tcp:<BACKEND_HOST>:<port>`, the address a name is exposed at.
fn tcp(port: u16) -> String {
    match BACKEND_HOST {
        IpAddr::V4(host) => format!("tcp:{host}:{port}"),
        IpAddr::V6(host) => format!("tcp:[{host}]:{port}"),
    }
}

/// A TCP server behind a name, on [`BACKEND_HOST`] at a port of its own, that says its label, then
/// a newline, to each connection, and then echoes it. Dropping it stops it.
struct Backend {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Backend {
    fn serve(label: &'static str) -> Self {
        let port = free_port();
        let addr = SocketAddr::new(BACKEND_HOST, port);
        // A port `free_port` just let go of may still be held for a moment by a process another
        // test is starting.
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

/// Connect to `addr`, as a program on this device would.
fn connect(addr: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect_timeout(&addr, WAIT)
        .unwrap_or_else(|err| panic!("connect {addr}: {err}"));
    stream.set_read_timeout(Some(WAIT)).expect("a read timeout");
    stream
}

/// The label the server at the far end of `stream` said.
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

/// Whether anything accepts a connection at `addr` now.
///
/// Each attempt runs to its end, refused or made, so none reaches a listener after it is given up
/// on.
fn listens(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, WAIT).is_ok()
}

/// Wait up to 10 seconds for nothing to listen at `addr`.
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

/// This node, run by the `noos` binary in a data directory of its own, counting up from [`FIRST`]
/// and answering DNS queries at a port of its own.
fn this_node() -> Noos {
    let mut run = Noos::new();
    run.env(DNS_VAR, FIRST.to_string());
    answer_on_a_port_of_its_own(&mut run);
    run
}

/// What `noos <args>` exited with, printed and said.
fn run(noos: &mut Noos, args: &[&str]) -> std::process::Output {
    noos.reset_args()
        .args(args)
        .output()
        .expect("run the noos binary")
}

/// Run `noos <args>` and expect it to exit 0 and say nothing on stderr. Returns its stdout.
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

/// Run `noos <args>` and expect it to exit 0 and print nothing anywhere.
fn quiet(noos: &mut Noos, args: &[&str]) {
    assert_eq!(
        stdout_of(noos, args),
        "",
        "`noos {}` printed",
        args.join(" ")
    );
}

/// What `noos dns` prints.
fn dns(noos: &mut Noos) -> String {
    stdout_of(noos, &["dns"])
}

/// A line of `noos dns`: the name, its address and port, and whether the node listens there.
type Line<'a> = (&'a str, Ipv4Addr, u16, bool);

/// The line for `name`, the `k`th name the node learned, at `port`: listening when this device has
/// its address.
fn served(name: &str, k: u32, port: u16) -> Line<'_> {
    (name, nth(k), port, exists(nth(k)))
}

/// `noos dns`'s output while on and answering DNS queries on `server`, with `lines` in the order
/// given: `on, answering on <server>`, then each name padded with spaces to the longest name's
/// length plus two, then `<ADDRESS>:<PORT>` padded to the longest of those plus two, then
/// `listening` or `not listening`.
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

/// Wait up to 10 seconds for `noos dns` to print `expected`, and fail with what it printed last if
/// it never does.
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

/// This node, run by the `noos` binary and counting up from [`FIRST`], in a network with an
/// inviter.
///
/// Its fields go in the order they stop: this node before its `NOOS_HOME`.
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

/// `noos dns` prints `off` on a node it was never turned on for, and starts the node when it isn't
/// running, like `noos services`.
#[test]
fn dns_is_off_until_turned_on_and_starts_the_node() {
    let mut run = this_node();

    assert_eq!(dns(&mut run), "off\n");
    assert!(node_running(run.config()), "`noos dns` started the node");
}

/// `noos dns on` and `noos dns off` print nothing, also when it already is so, and each starts the
/// node when it isn't running. With no names, `noos dns` prints its first line alone.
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

/// On and off are kept across restarts: a node that was on serves its names again once it starts,
/// with no `noos dns on`, and one that was off doesn't.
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

/// `noos dns` prints one line per name `noos services` lists with a port, ordered by name: the name
/// padded to the longest name's length plus two, then `<ADDRESS>:<PORT>` padded to the longest of
/// those plus two, then `listening`. A name with no port has no line.
///
/// Every `127.x.x.x` address exists on Linux and Windows, so the node listens on each of them.
#[cfg(not(target_os = "macos"))]
#[test]
fn dns_prints_each_name_with_its_address_and_port_padded() {
    let (web, long, db) = (free_port(), free_port(), free_port());
    let mut run = Noos::new();
    // Addresses that differ in length.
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

    // Every port `free_port` gives has five digits.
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

/// Without `NOOS_TEST_DNS_ADDRESSES`, or with it empty, the first name the node learns has
/// `127.77.0.1`. On macOS, which doesn't have that address until it is added, its line shows `not
/// listening`.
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

/// `NOOS_TEST_DNS_ADDRESSES` makes the node count up from the address it names, and every address
/// counts: after `127.77.0.254` come `127.77.0.255` and `127.77.1.0`.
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

/// Each name takes the lowest address no other name has, in the order the node first learns the
/// names, while DNS is off too; the lines are still ordered by name.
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

/// A name `noos services` lists with no port, here one only a member on the previous release
/// exposes, takes an address all the same, and has no line until it has a port.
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

/// A name keeps its address while no node exposes it, so the next name takes another, and across
/// restarts.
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

/// Each connection to a name's address goes to the node that exposes it, as with `noos forward
/// <NAME>`, and bytes pass both ways. When the name's port changes, here as this node takes the
/// name over at another port, the node moves to the new port; a connection already open on the
/// old one stays open.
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

/// A node in no network serves the names it exposes itself.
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

/// A connection the node that exposes the name doesn't accept, as nothing listens at the address
/// it exposes, is closed without any bytes, and the node keeps listening.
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

/// A connection for a name whose node can't be reached is closed without any bytes.
#[test]
fn a_connection_for_a_node_that_cannot_be_reached_is_closed_without_any_bytes() {
    let port = dns_port();
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    // A node of the test's own, so it gives up on a member sooner than a person's would.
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

    // It goes away, and is still listed with the name it gave.
    drop(member);

    let mut stream = connect(at(0, backend.port));
    assert_eq!(read_to_close(&mut stream), b"", "closed without any bytes");
}

/// Once its name is unexposed, the node stops listening on its address, and a connection already
/// open there stays open.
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

/// Once `noos dns off` exits, the node stops listening on every address within 10 seconds, and a
/// connection already open stays open.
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

/// While the node can't listen on a name's address and port, as something else listens there,
/// its line shows `not listening`; within 10 seconds of the port being free, it listens there.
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

/// The node listens on the name's own address alone: not on any other address at the name's
/// port, `127.0.0.1`, another `127.77.x.x` address or `::1` included.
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

/// A `NOOS_TEST_DNS_ADDRESSES` that isn't an IPv4 loopback address stops the node from starting,
/// and says what it takes; so does every command, as for the other variables.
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
