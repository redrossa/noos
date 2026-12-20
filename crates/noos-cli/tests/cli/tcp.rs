//! `noos expose` and `noos forward` with TCP addresses, `tcp:<HOST>:<PORT>`, on every platform.
//!
//! Each test puts a TCP server of its own behind a name a node exposes, or listens with
//! `noos forward` and connects to it the way a program on this machine would. The member is a
//! node inside the test ([`Inviter`]), or this node itself. The Unix-socket side of the same
//! commands is `expose.rs`'s and `forward.rs`'s; the tests here that mix the two run on Unix only.
//! Ctrl+C on Windows is `windows.rs`'s.
//!
//! A port is picked by asking the system for a free one and letting it go again, so a test that
//! listens there is not racing anything else of its own.

use std::{
    io::{Read, Write},
    net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU16, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use noos_node::NodeId;
use tempfile::TempDir;

use crate::common::{
    Inviter, Noos, Running, STRANGER_HEX, joined_node, node_id, node_running, wait_until,
};

/// How long a test waits for a server to be connected to, or for bytes to arrive.
const WAIT: Duration = Duration::from_secs(10);

/// What `noos forward` says for a host it won't listen on.
const NOT_LOOPBACK: &str = "noos: noos forward listens only on 127.0.0.1, [::1] or localhost\n";

/// A port nothing listens on right now, on 127.0.0.1 and, where this machine has it, on `::1`.
///
/// Taken from below the ports a system hands out for outgoing connections, which start at 32768
/// on Linux and 49152 on macOS and Windows: a port a test lets go of and binds again a moment
/// later could otherwise be the source port of some connection by then. Each call in this process
/// takes the next one, so tests running side by side don't pick the same.
///
/// Each port is probed by listening on it and letting it go again, which [`free_port_probing`]
/// makes safe from the copies of those probes other processes may hold.
pub(crate) fn free_port() -> u16 {
    free_port_probing(TcpListener::bind, WAIT)
}

/// [`free_port`], listening on each address it probes with `bind`, and searching for at most
/// `wait`: [`TcpListener::bind`] and [`WAIT`], but in the tests of it.
///
/// Must count up through the ports as [`free_port`] describes, from 20000 for 12000 ports, starting
/// at this process's ID modulo 12000 and taking the next port on each call in this process. A port
/// is free when `bind` succeeds on 127.0.0.1 and, where [`has_ipv6`], on `::1`.
///
/// On Linux and macOS, it must also return only a port nothing accepts connections on any more
/// once its probes are let go of, on 127.0.0.1 or, where [`has_ipv6`], `::1`; a port something
/// still accepts connections on, or that doesn't refuse a connection at once, is passed over and
/// the next one probed. The whole search takes at most `wait`, each connection only what is
/// left of it, and past that it fails, saying how many ports it tried and why the last didn't do. A
/// process that another test is starting holds a copy of every socket this process has open,
/// until it runs its program, so a probe let go of here can still be listening there. A program
/// that then listens at the port, such as `noos forward`, can't, and a connection to the port
/// goes to the copy instead, which resets it as that process runs its program: so
/// `tcp::forward_listens_on_localhost_and_ipv6_loopback` read `Connection reset by peer` once.
/// After its probes are let go of, connecting is how it sees a copy: a connection that is
/// refused means no socket there listens, and none can start to, since the probes are gone from
/// this process.
///
/// On Windows, a process doesn't inherit sockets, so there is no copy to look for, and it doesn't
/// connect: a refused connection there takes about a second, which every test that takes a port
/// would pay.
pub(crate) fn free_port_probing(
    bind: impl Fn(SocketAddr) -> std::io::Result<TcpListener>,
    wait: Duration,
) -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    const FIRST: u16 = 20_000;
    const COUNT: u16 = 12_000;

    let ipv6 = has_ipv6();
    let start = u16::try_from(std::process::id() & u32::from(u16::MAX)).expect("16 bits") % COUNT;
    let deadline = Instant::now() + wait;
    let mut tried = 0;
    loop {
        // Each term below COUNT, so their sum fits in a u16 however far NEXT has counted.
        let port = FIRST + (start + NEXT.fetch_add(1, Ordering::SeqCst) % COUNT) % COUNT;
        tried += 1;
        let mut addrs = vec![v4(port)];
        if ipv6 {
            addrs.push(v6(port));
        }
        let last = if let Some(taken) = addrs.iter().find(|addr| bind(**addr).is_err()) {
            format!("{taken} could not be listened on")
        } else {
            match copy_still_listens(&addrs, deadline) {
                None => return port,
                Some(why) => why,
            }
        };
        assert!(
            Instant::now() < deadline,
            "no free port within {wait:?}: tried {tried} ports, and the last, {port}: {last}"
        );
    }
}

/// Why a port is passed over, when something may still accept connections at any of `addrs`,
/// whose probes this process has let go of: a copy of a probe that a process another test is
/// starting holds. Each connection takes at most what is left until `deadline`.
#[cfg(unix)]
fn copy_still_listens(addrs: &[SocketAddr], deadline: Instant) -> Option<String> {
    addrs.iter().find_map(|addr| {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Some(format!("no time was left to connect to {addr}"));
        }
        match TcpStream::connect_timeout(addr, left) {
            Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => None,
            Err(err) => Some(format!("connecting to {addr} was not refused: {err}")),
            Ok(_) => Some(format!("something still accepts connections at {addr}")),
        }
    })
}

/// On Windows, a process doesn't inherit sockets, so no copy can listen: see [`free_port_probing`].
#[cfg(windows)]
fn copy_still_listens(_addrs: &[SocketAddr], _deadline: Instant) -> Option<String> {
    None
}

/// Whether this machine can listen on `::1`. Some containers have no IPv6 at all, and there
/// the IPv6 halves of these tests have nothing to check.
pub(crate) fn has_ipv6() -> bool {
    TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_ok()
}

pub(crate) fn v4(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

pub(crate) fn v6(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv6Addr::LOCALHOST, port))
}

/// A TCP server of the test's own, at an address a node exposes.
///
/// It either echoes every connection back, or hands each one to the test, which is how a test
/// sees what arrived at the exposed end. Dropping it stops it.
pub(crate) struct Server {
    accepted: mpsc::Receiver<TcpStream>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    /// A server at `addr` that hands each connection to [`Server::next`].
    pub(crate) fn bind(addr: SocketAddr) -> Self {
        Self::serve(addr, false)
    }

    /// A server at `addr` that writes back whatever each connection sends it, until that
    /// connection closes.
    pub(crate) fn echo(addr: SocketAddr) -> Self {
        Self::serve(addr, true)
    }

    fn serve(addr: SocketAddr, echo: bool) -> Self {
        // A port `free_port` just let go of may still be held for a moment by a process another
        // test is starting, which on Unix holds a copy of every socket until it runs its program.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let listener = loop {
            match TcpListener::bind(addr) {
                Ok(listener) => break listener,
                Err(err)
                    if err.kind() == std::io::ErrorKind::AddrInUse
                        && std::time::Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("bind {addr}: {err}"),
            }
        };
        listener
            .set_nonblocking(true)
            .expect("a listener that can be stopped");
        let (tx, accepted) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));

        let stopping = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).expect("a blocking stream");
                        if echo {
                            thread::spawn(move || {
                                let mut reader = stream.try_clone().expect("clone the stream");
                                let mut writer = stream;
                                let _ = std::io::copy(&mut reader, &mut writer);
                            });
                        } else if tx.send(stream).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            accepted,
            stop,
            thread: Some(thread),
        }
    }

    /// The next connection made to this server.
    pub(crate) fn next(&self) -> TcpStream {
        let stream = self
            .accepted
            .recv_timeout(WAIT)
            .expect("a connection to the exposed address");
        stream.set_read_timeout(Some(WAIT)).expect("a read timeout");
        stream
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

/// Connect to `addr`, the way a program on this machine would.
pub(crate) fn connect(addr: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect_timeout(&addr, WAIT)
        .unwrap_or_else(|err| panic!("connect {addr}: {err}"));
    stream.set_read_timeout(Some(WAIT)).expect("a read timeout");
    stream
}

/// Wait until something listens at `addr`, connecting with `connect`, and return the first
/// connection made, which the caller then uses like any other.
///
/// Each attempt runs to its end, with no time limit of the wait's own. An attempt given up on
/// while still under way can reach the listener afterwards: on Windows, a connection to a port
/// nothing listens on yet is tried again 500 ms later. The listener would then get a connection
/// nobody uses, and `noos forward` would report refusing it. A connection on this machine ends
/// soon on its own, refused or made, so the wait still ends.
pub(crate) fn first_connection(
    addr: SocketAddr,
    connect: impl Fn(SocketAddr) -> std::io::Result<TcpStream>,
) -> TcpStream {
    let mut first = None;
    wait_until("`noos forward` to listen", || {
        first = connect(addr).ok();
        first.is_some()
    });
    let first = first.expect("a connection");
    first.set_read_timeout(Some(WAIT)).expect("a read timeout");
    first
}

/// Run `noos forward <node>:<name> <address>`, wait until it accepts connections at `addr`, and
/// return it with that first connection, which is joined like any other.
pub(crate) fn forward(
    run: &mut Noos,
    node: NodeId,
    name: &str,
    address: &str,
    addr: SocketAddr,
) -> (Running, TcpStream) {
    let running = run
        .reset_args()
        .args(["forward", &format!("{node}:{name}"), address])
        .spawn();

    (running, first_connection(addr, TcpStream::connect))
}

/// Send `bytes` on `stream` and read the same bytes back, as an echo server answers them.
pub(crate) fn echoes(stream: &mut TcpStream, bytes: &[u8]) {
    stream.write_all(bytes).expect("write to the forward");
    let mut back = vec![0; bytes.len()];
    stream
        .read_exact(&mut back)
        .expect("read the echo back through the forward");
    assert_eq!(back, bytes, "the bytes came back unchanged");
}

/// Everything `stream` has to read until it is closed, which must come within [`WAIT`].
///
/// A connection closed with bytes this end wrote still unread reads as reset or aborted rather
/// than ended, which is a close all the same.
pub(crate) fn read_to_close(stream: &mut TcpStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return bytes,
            Ok(read) => bytes.extend_from_slice(&chunk[..read]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => (),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                ) =>
            {
                return bytes;
            }
            Err(err) => panic!("the connection is closed, not left hanging: {err}"),
        }
    }
}

/// Stop a running `noos forward` with `signal`, and expect it to exit 0 having printed nothing.
#[cfg(unix)]
fn stop(mut running: Running, signal: &str) {
    running.signal(signal);
    let status = running.wait();
    assert!(status.success(), "`noos forward` exited with {status}");
    assert_eq!(running.stdout_text(), "", "printed nothing");
    assert_eq!(running.stderr_text(), "", "said nothing");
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

/// Run `noos <args>` and expect exit `code`, nothing printed, and exactly `error` said.
fn fails_with(noos: &mut Noos, args: &[&str], code: i32, error: &str) {
    let output = run(noos, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(code),
        "`noos {}`: {stderr}",
        args.join(" ")
    );
    assert_eq!(stderr, error, "`noos {}`", args.join(" "));
    assert!(
        output.stdout.is_empty(),
        "`noos {}` printed",
        args.join(" ")
    );
}

/// A connection that can't be joined is closed without any bytes, `noos forward` says why in one
/// line, and keeps running.
pub(crate) fn refused(running: &mut Running, mut stream: TcpStream, error: &str) {
    assert_eq!(read_to_close(&mut stream), b"", "closed without any bytes");
    assert_eq!(running.stderr_line(), error);
    assert!(running.try_wait().is_none(), "`noos forward` keeps running");
}

/// A `noos` node in a network with `inviter`, which exposes `name` at `address`.
///
/// Its fields go in the order they stop: this node before its `NOOS_HOME`.
struct TwoNodes {
    run: Noos,
    _home: TempDir,
    inviter: Inviter,
}

impl TwoNodes {
    fn exposing_tcp(name: &str, address: &str) -> Self {
        let inviter = Inviter::spawn();
        inviter.node().expose_tcp(name, address);
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let run = joined_node(&home, &inviter);

        Self {
            run,
            _home: home,
            inviter,
        }
    }
}

/// `noos exposed`'s output for `entries`, in the order given: each name padded to the longest
/// name's length plus two, then its address.
fn listing(entries: &[(&str, &str)]) -> String {
    use std::fmt::Write as _;
    let width = entries
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(0)
        + 2;
    entries
        .iter()
        .fold(String::new(), |mut text, (name, address)| {
            let _ = writeln!(text, "{name:width$}{address}");
            text
        })
}

/// Text starting with `tcp:` that isn't a TCP address of the stated form is a usage error, exit 2,
/// for both commands, before a node is started.
#[test]
fn a_tcp_address_not_of_the_stated_form_is_a_usage_error() {
    let target = format!("{STRANGER_HEX}:web");
    for args in [
        vec!["expose", "web", "tcp:host:80"],
        vec!["expose", "web", "tcp:127.0.0.1:0"],
        vec!["expose", "web", "tcp:127.0.0.1:080"],
        vec!["expose", "web", "tcp:::1:80"],
        vec!["forward", &target, "tcp:localhost:65536"],
        vec!["forward", &target, "tcp:[::1]"],
    ] {
        let mut noos = Noos::new();
        let output = run(&mut noos, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "`noos {args:?}`: {stderr}");
        assert!(
            stderr.starts_with("error: invalid value"),
            "clap's usage error for `noos {args:?}`: {stderr}",
        );
        assert_eq!(output.stdout, b"");
        assert!(
            !node_running(noos.config()),
            "`noos {args:?}` started no node"
        );
    }
}

/// `noos expose <NAME> tcp:<HOST>:<PORT>` prints nothing and exits 0 whether or not anything
/// listens there, and `noos exposed` lists the address as it was given, among the others.
#[test]
fn exposing_a_tcp_address_lists_it_as_given() {
    let mut noos = Noos::new();
    let entries = [
        ("model", "tcp:127.0.0.1:11434"),
        ("ipv6", "tcp:[::1]:8080"),
        ("long-ipv6", "tcp:[0:0:0:0:0:0:0:1]:80"),
        ("named", "tcp:localhost:65535"),
        ("lan", "tcp:192.0.2.7:1"),
    ];
    for (name, address) in entries {
        assert_eq!(stdout_of(&mut noos, &["expose", name, address]), "");
    }

    let expected = listing(&[
        ("ipv6", "tcp:[::1]:8080"),
        ("lan", "tcp:192.0.2.7:1"),
        ("long-ipv6", "tcp:[0:0:0:0:0:0:0:1]:80"),
        ("model", "tcp:127.0.0.1:11434"),
        ("named", "tcp:localhost:65535"),
    ]);
    assert_eq!(stdout_of(&mut noos, &["exposed"]), expected);

    // Kept across a restart, like a path.
    stdout_of(&mut noos, &["stop"]);
    assert_eq!(stdout_of(&mut noos, &["exposed"]), expected);

    // Exposing a name again replaces its address.
    stdout_of(&mut noos, &["expose", "model", "tcp:localhost:11435"]);
    stdout_of(&mut noos, &["unexpose", "lan"]);
    assert_eq!(
        stdout_of(&mut noos, &["exposed"]),
        listing(&[
            ("ipv6", "tcp:[::1]:8080"),
            ("long-ipv6", "tcp:[0:0:0:0:0:0:0:1]:80"),
            ("model", "tcp:localhost:11435"),
            ("named", "tcp:localhost:65535"),
        ])
    );
}

/// A member's connection to an exposed TCP address goes to that address, connected from the
/// exposing node, and `noos forward` listens on a TCP address: bytes pass both ways, in order and
/// unchanged, and it prints nothing while it works.
#[test]
fn a_members_tcp_address_is_forwarded_to_a_tcp_address() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    let mut nodes = TwoNodes::exposing_tcp("model", &format!("tcp:127.0.0.1:{port}"));
    let local = free_port();

    let (running, mut stream) = forward(
        &mut nodes.run,
        nodes.inviter.id(),
        "model",
        &format!("tcp:127.0.0.1:{local}"),
        v4(local),
    );
    echoes(&mut stream, b"hello");

    // More than any buffer on the way holds, written while it is read back.
    let big: Vec<u8> = (0..1 << 20).map(|i: u32| (i % 251) as u8).collect();
    let mut writer = stream.try_clone().expect("clone the stream");
    let sent = big.clone();
    let writing = thread::spawn(move || writer.write_all(&sent).expect("write a megabyte"));
    let mut back = vec![0; big.len()];
    stream.read_exact(&mut back).expect("read a megabyte back");
    writing.join().expect("the writer finished");
    assert!(back == big, "a megabyte came back in order and unchanged");

    // Another connection, at the same time, is a connection of its own.
    let mut second = connect(v4(local));
    echoes(&mut second, b"second");
    echoes(&mut stream, b"first again");
    drop((stream, second));

    stop_quietly(running);
}

/// Stop a `noos forward` that is still running, and expect it to have printed and said nothing:
/// with SIGTERM on Unix, and on Windows, which has no SIGTERM, by ending it (Ctrl+C there is
/// `windows.rs`'s).
pub(crate) fn stop_quietly(mut running: Running) {
    assert!(
        running.try_wait().is_none(),
        "`noos forward` is still running"
    );

    #[cfg(unix)]
    stop(running, "TERM");

    #[cfg(windows)]
    {
        running.kill();
        assert_eq!(running.stdout_text(), "", "printed nothing");
        assert_eq!(running.stderr_text(), "", "said nothing");
    }
}

/// When the local end closes, the exposed end is closed once the bytes already written have
/// arrived, and the other way around.
#[test]
fn closing_either_end_closes_the_other_after_its_bytes() {
    let port = free_port();
    let server = Server::bind(v4(port));
    let mut nodes = TwoNodes::exposing_tcp("web", &format!("tcp:127.0.0.1:{port}"));
    let local = free_port();
    let (running, mut stream) = forward(
        &mut nodes.run,
        nodes.inviter.id(),
        "web",
        &format!("tcp:127.0.0.1:{local}"),
        v4(local),
    );

    stream.write_all(b"goodbye").expect("write to the forward");
    drop(stream);
    let mut far = server.next();
    assert_eq!(read_to_close(&mut far), b"goodbye");

    let mut stream = connect(v4(local));
    let mut far = server.next();
    far.write_all(b"farewell")
        .expect("write from the exposed end");
    drop(far);
    assert_eq!(read_to_close(&mut stream), b"farewell");

    stop_quietly(running);
}

/// A node forwards a TCP address it exposes itself, in no network.
#[test]
fn this_nodes_own_tcp_address_is_forwarded() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    let mut run = Noos::new();
    stdout_of(
        &mut run,
        &["expose", "web", &format!("tcp:127.0.0.1:{port}")],
    );
    let this = node_id(run.config());
    let local = free_port();

    let (running, mut stream) = forward(
        &mut run,
        this,
        "web",
        &format!("tcp:127.0.0.1:{local}"),
        v4(local),
    );

    echoes(&mut stream, b"to myself");
    stop_quietly(running);
}

/// An exposed `localhost` is connected to on 127.0.0.1 or on `::1`, whichever accepts.
#[test]
fn an_exposed_localhost_is_reached_on_ipv4_or_ipv6() {
    let mut addrs = vec![v4(free_port())];
    if has_ipv6() {
        addrs.push(v6(free_port()));
    }

    for addr in addrs {
        let _server = Server::echo(addr);
        let mut run = Noos::new();
        let port = addr.port();
        stdout_of(
            &mut run,
            &["expose", "web", &format!("tcp:localhost:{port}")],
        );
        let this = node_id(run.config());
        let local = free_port();

        let (running, mut stream) = forward(
            &mut run,
            this,
            "web",
            &format!("tcp:127.0.0.1:{local}"),
            v4(local),
        );

        echoes(&mut stream, format!("through {addr}").as_bytes());
        stop_quietly(running);
    }
}

/// `noos forward` on `localhost` listens on 127.0.0.1 and on `::1`, and on `[::1]` on `::1`.
#[test]
fn forward_listens_on_localhost_and_ipv6_loopback() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    let mut run = Noos::new();
    stdout_of(
        &mut run,
        &["expose", "web", &format!("tcp:127.0.0.1:{port}")],
    );
    let this = node_id(run.config());

    let local = free_port();
    let (running, mut stream) = forward(
        &mut run,
        this,
        "web",
        &format!("tcp:localhost:{local}"),
        v4(local),
    );
    echoes(&mut stream, b"over IPv4");
    if has_ipv6() {
        echoes(&mut connect(v6(local)), b"over IPv6");
    }
    drop(stream);
    stop_quietly(running);

    if has_ipv6() {
        let local = free_port();
        let (running, mut stream) = forward(
            &mut run,
            this,
            "web",
            &format!("tcp:[::1]:{local}"),
            v6(local),
        );
        echoes(&mut stream, b"over [::1]");
        assert!(
            TcpStream::connect_timeout(&v4(local), Duration::from_secs(1)).is_err(),
            "[::1] is not 127.0.0.1"
        );
        drop(stream);
        stop_quietly(running);
    }
}

/// `noos forward` listens only on loopback: any other host fails with exit 2, before anything
/// else, so not even a node is started, and whatever else would have failed isn't reported.
#[test]
fn forward_refuses_a_host_that_is_not_loopback() {
    let target = format!("{STRANGER_HEX}:web");
    for host in [
        "0.0.0.0",
        "192.0.2.7",
        "127.0.0.2",
        "[::]",
        "[fe80::1]",
        "[::ffff:127.0.0.1]",
    ] {
        let mut noos = Noos::new();
        let address = format!("tcp:{host}:{}", free_port());
        fails_with(&mut noos, &["forward", &target, &address], 2, NOT_LOOPBACK);
        assert!(
            !node_running(noos.config()),
            "`noos forward {address}` started no node"
        );
    }
}

/// When it can't listen, such as when the port is in use, `noos forward` fails with exit 1, and
/// says so before it says anything about the member.
#[test]
fn forward_fails_when_it_cannot_listen() {
    let taken = TcpListener::bind("127.0.0.1:0").expect("a port to take");
    let port = taken.local_addr().expect("its address").port();
    let mut run = Noos::new();
    stdout_of(&mut run, &["expose", "web", "tcp:127.0.0.1:1"]);
    let this = node_id(run.config());

    for address in [
        format!("tcp:127.0.0.1:{port}"),
        format!("tcp:localhost:{port}"),
    ] {
        fails_with(
            &mut run,
            &["forward", &format!("{this}:web"), &address],
            1,
            &format!("noos: could not listen on {address}\n"),
        );
        // A member in a network this node isn't in: the port is still what is reported.
        fails_with(
            &mut run,
            &["forward", &format!("{STRANGER_HEX}:web"), &address],
            1,
            &format!("noos: could not listen on {address}\n"),
        );
    }
}

/// A connection that can't be joined is closed without any bytes and reported in one line, as for
/// a Unix socket, and `noos forward` keeps running.
#[test]
fn a_connection_that_cannot_be_joined_is_reported() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    let mut nodes = TwoNodes::exposing_tcp("web", &format!("tcp:127.0.0.1:{port}"));
    let member = nodes.inviter.id();
    let local = free_port();

    let (mut running, stream) = forward(
        &mut nodes.run,
        member,
        "db",
        &format!("tcp:127.0.0.1:{local}"),
        v4(local),
    );

    refused(
        &mut running,
        stream,
        &format!("noos: {member} does not expose db"),
    );
    refused(
        &mut running,
        connect(v4(local)),
        &format!("noos: {member} does not expose db"),
    );
}

/// When nothing accepts connections at an exposed TCP address, the connection is reported as the
/// member not connecting, as for a Unix socket: for a member's address, and for this node's own.
#[test]
fn nothing_at_an_exposed_tcp_address_is_reported() {
    let port = free_port();
    let mut nodes = TwoNodes::exposing_tcp("web", &format!("tcp:127.0.0.1:{port}"));
    let member = nodes.inviter.id();
    let local = free_port();
    let (mut running, stream) = forward(
        &mut nodes.run,
        member,
        "web",
        &format!("tcp:127.0.0.1:{local}"),
        v4(local),
    );
    refused(
        &mut running,
        stream,
        &format!("noos: {member} could not connect to web"),
    );
    drop(running);

    let mut run = Noos::new();
    stdout_of(
        &mut run,
        &["expose", "web", &format!("tcp:localhost:{port}")],
    );
    let this = node_id(run.config());
    let local = free_port();
    let (mut running, stream) = forward(
        &mut run,
        this,
        "web",
        &format!("tcp:127.0.0.1:{local}"),
        v4(local),
    );
    refused(
        &mut running,
        stream,
        &format!("noos: {this} could not connect to web"),
    );
}

/// On Ctrl+C or SIGTERM, `noos forward` closes its open connections, stops listening, and exits 0.
#[cfg(unix)]
#[test]
fn a_signal_stops_listening_and_exits_zero() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    let mut run = Noos::new();
    stdout_of(
        &mut run,
        &["expose", "web", &format!("tcp:127.0.0.1:{port}")],
    );
    let this = node_id(run.config());

    for signal in ["INT", "TERM"] {
        let local = free_port();
        let (running, mut stream) = forward(
            &mut run,
            this,
            "web",
            &format!("tcp:localhost:{local}"),
            v4(local),
        );
        echoes(&mut stream, b"before");

        stop(running, signal);

        assert_eq!(
            read_to_close(&mut stream),
            b"",
            "SIG{signal} closed the open connection"
        );
        assert!(
            TcpStream::connect_timeout(&v4(local), Duration::from_secs(1)).is_err(),
            "SIG{signal} stopped it listening"
        );
        assert!(
            TcpListener::bind(v4(local)).is_ok(),
            "SIG{signal} let the port go"
        );
    }
}

/// A Unix socket a member exposes is forwarded to a TCP address.
#[cfg(unix)]
#[test]
fn a_unix_socket_is_forwarded_to_a_tcp_address() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let exposed = sockets.path().join("web.sock");
    let listener = std::os::unix::net::UnixListener::bind(&exposed).expect("bind a socket");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            thread::spawn(move || {
                let mut reader = stream.try_clone().expect("clone the stream");
                let mut writer = stream;
                let _ = std::io::copy(&mut reader, &mut writer);
            });
        }
    });
    let inviter = Inviter::spawn();
    inviter.node().expose("web", &exposed);
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);
    let local = free_port();

    let (running, mut stream) = forward(
        &mut run,
        inviter.id(),
        "web",
        &format!("tcp:127.0.0.1:{local}"),
        v4(local),
    );

    echoes(&mut stream, b"socket to port");
    stop(running, "TERM");
}

/// A TCP address a member exposes is forwarded to a Unix socket.
#[cfg(unix)]
#[test]
fn a_tcp_address_is_forwarded_to_a_unix_socket() {
    use std::os::unix::{fs::FileTypeExt, net::UnixStream};

    let port = free_port();
    let _server = Server::echo(v4(port));
    let mut nodes = TwoNodes::exposing_tcp("web", &format!("tcp:127.0.0.1:{port}"));
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let local = sockets.path().join("local.sock");

    let running = nodes
        .run
        .reset_args()
        .args(["forward", &format!("{}:web", nodes.inviter.id())])
        .arg(&local)
        .spawn();
    wait_until("`noos forward` to serve its socket", || {
        std::fs::symlink_metadata(&local).is_ok_and(|meta| meta.file_type().is_socket())
    });

    let mut stream = UnixStream::connect(&local).expect("connect to the forward");
    stream.set_read_timeout(Some(WAIT)).expect("a read timeout");
    stream.write_all(b"port to socket").expect("write");
    let mut back = [0; 14];
    stream.read_exact(&mut back).expect("read the echo back");
    assert_eq!(&back, b"port to socket");

    drop(stream);
    stop(running, "TERM");
    assert!(
        std::fs::symlink_metadata(&local).is_err(),
        "the socket is removed"
    );
}

/// The search for a free port takes at most its wait, [`WAIT`] in [`free_port`]: when no port
/// will do, it fails then, saying how many ports it tried and why the last didn't do, rather than
/// searching on. The wait here is short, so the search takes few of the ports other tests use.
#[test]
#[should_panic(expected = "no free port within 50ms: tried")]
fn the_search_for_a_free_port_ends_within_its_wait() {
    free_port_probing(
        |addr| {
            thread::sleep(Duration::from_millis(5));
            Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!("{addr} is taken"),
            ))
        },
        Duration::from_millis(50),
    );
}

/// A port whose probe is still listening elsewhere once it is let go of is not given out: a
/// process another test is starting holds a copy of every socket this process has open, until
/// it runs its program. The copy here is held for the whole test, so the port can only be passed
/// over. The port given instead is one nothing accepts connections on, and that can be listened
/// on, on 127.0.0.1 and, where this machine has it, on `::1`.
#[cfg(unix)]
#[test]
fn a_port_whose_probe_is_still_listening_elsewhere_is_not_given_out() {
    let copies: Arc<std::sync::Mutex<Vec<TcpListener>>> = Arc::default();
    let holding = Arc::clone(&copies);
    let bind = move |addr: SocketAddr| {
        let probe = TcpListener::bind(addr)?;
        let mut copies = holding.lock().expect("the copies");
        if copies.is_empty() {
            // The copy a process that is starting holds of the first probe.
            copies.push(probe.try_clone().expect("copy the probe"));
        }
        Ok(probe)
    };

    let port = free_port_probing(bind, WAIT);

    let copies = copies.lock().expect("the copies");
    let held = copies
        .first()
        .expect("a port was probed")
        .local_addr()
        .expect("the copy's address");
    assert_ne!(port, held.port(), "the port still listening elsewhere");
    assert!(
        TcpStream::connect_timeout(&held, WAIT).is_ok(),
        "the copy is still listening at {held}"
    );

    let mut addrs = vec![v4(port)];
    if has_ipv6() {
        addrs.push(v6(port));
    }
    for addr in addrs {
        let refused = TcpStream::connect_timeout(&addr, WAIT);
        assert!(
            refused.is_err(),
            "nothing accepts connections at {addr}, which was given out"
        );
        assert!(TcpListener::bind(addr).is_ok(), "{addr} can be listened on");
    }
}

/// Waiting for a listener leaves it no connection but the one the wait returns, even when an
/// attempt to connect takes longer than the wait would give it. On Windows, an attempt that finds
/// nothing listening yet tries again 500 ms later, and that try may reach `noos forward` once it
/// listens. The first attempt here stands for that one.
#[test]
fn waiting_for_a_listener_leaves_no_connection_it_does_not_use() {
    let listener = TcpListener::bind(v4(0)).expect("a listener");
    let addr = listener.local_addr().expect("its address");
    let attempts = Arc::new(AtomicU16::new(0));
    let connect = move |addr: SocketAddr| {
        if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            thread::sleep(Duration::from_millis(700));
        }
        TcpStream::connect(addr)
    };

    let mut first = first_connection(addr, connect);

    // Every connection that arrives while an attempt could still be under way.
    listener
        .set_nonblocking(true)
        .expect("a listener that can be polled");
    let mut accepted = Vec::new();
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < until {
        match listener.accept() {
            Ok((stream, _)) => accepted.push(stream),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => panic!("accept: {err}"),
        }
    }
    assert_eq!(
        accepted.len(),
        1,
        "the wait made {} connections, not just the one it returned",
        accepted.len()
    );

    // That one connection is the one the wait returned.
    let mut server = accepted.remove(0);
    server
        .set_nonblocking(false)
        .expect("a blocking connection");
    server
        .write_all(b"used")
        .expect("write to the listener's end");
    let mut said = [0; 4];
    first
        .read_exact(&mut said)
        .expect("read on the returned end");
    assert_eq!(&said, b"used");
}
