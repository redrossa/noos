//! `noos services`, and `noos forward <NAME> <PATH>` with no node ID: the names exposed anywhere
//! in the network, and a forward to whichever node exposes one.
//!
//! This node is the `noos` binary's; the members are nodes inside the test ([`Inviter`],
//! [`LocalNode`]). Every address here is a TCP address, so the tests run on Windows too, where
//! there are no Unix sockets. Each server a name stands for says a label of its own as a
//! connection arrives, which is how a test sees which node a connection went to.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use noos_node::NodeId;
use tempfile::TempDir;

use crate::common::{
    Inviter, LocalNode, Noos, Running, joined_node, listed, network, node_id, node_running,
    wait_until,
};
use crate::tcp::{connect, echoes, free_port, refused, stop_quietly, v4};

/// How long a test waits for bytes to arrive.
const WAIT: Duration = Duration::from_secs(10);

/// A TCP server that says its label, then a newline, to each connection, and then echoes it.
///
/// Dropping it stops it.
struct Labelled {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Labelled {
    /// A server on 127.0.0.1:`port` saying `label`.
    fn serve(port: u16, label: &'static str) -> Self {
        let addr = v4(port);
        // A port `free_port` just let go of may still be held for a moment by a process another
        // test is starting.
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
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Labelled {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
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

/// `tcp:127.0.0.1:<port>`.
fn tcp(port: u16) -> String {
    format!("tcp:127.0.0.1:{port}")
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

/// What `noos services` prints.
fn services(noos: &mut Noos) -> String {
    stdout_of(noos, &["services"])
}

/// `noos services`' output for `entries`, in the order given: each name padded to the longest
/// name's length plus two, then the node IDs that expose it, ordered by node ID.
fn listing(entries: &[(&str, &[NodeId])]) -> String {
    let width = entries
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(0)
        + 2;
    entries
        .iter()
        .map(|(name, nodes)| {
            let mut nodes = nodes.to_vec();
            nodes.sort();
            let nodes: Vec<String> = nodes.iter().map(NodeId::to_string).collect();
            format!("{name:width$}{}\n", nodes.join(" "))
        })
        .collect()
}

/// Wait up to 10 seconds for `noos services` to print `expected`, and fail with what it printed
/// last if it never does.
fn until_services(noos: &mut Noos, expected: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let shown = services(noos);
        if shown == expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "`noos services` printed:\n{shown}\nexpected:\n{expected}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// Run `noos forward <name> tcp:127.0.0.1:<port>`, wait until it accepts connections there, and
/// return it with that first connection, which is joined like any other.
fn forward_name(noos: &mut Noos, name: &str, port: u16) -> (Running, TcpStream) {
    let running = noos
        .reset_args()
        .args(["forward", name, &tcp(port)])
        .spawn();

    let mut first = None;
    wait_until("`noos forward` to listen", || {
        first = TcpStream::connect_timeout(&v4(port), Duration::from_millis(500)).ok();
        first.is_some()
    });
    let first = first.expect("a connection");
    first.set_read_timeout(Some(WAIT)).expect("a read timeout");

    (running, first)
}

/// This node, run by the `noos` binary, in a network with an inviter.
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
        let run = joined_node(&home, &inviter);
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

/// A member that joins `inviter`'s network, in a data directory of its own.
struct Member {
    node: LocalNode,
    _home: TempDir,
}

impl Member {
    fn join(inviter: &Inviter) -> Self {
        Self::join_with(inviter, |_| ())
    }

    fn join_with(inviter: &Inviter, change: impl FnOnce(&mut noos_node::Config)) -> Self {
        let home = tempfile::tempdir().expect("a member's NOOS_HOME");
        let node = LocalNode::in_dir_with(&home, change);
        node.join(inviter);
        Self { node, _home: home }
    }

    fn id(&self) -> NodeId {
        self.node.id()
    }
}

/// Whether the services `node` lists name `name` as exposed by `by`.
fn lists(node: &LocalNode, name: &str, by: NodeId) -> bool {
    node.services()
        .iter()
        .any(|service| service.name.as_str() == name && service.nodes.contains(&by))
}

/// Every file under `dir`, as bytes, leaving out what can't be read, such as a socket.
fn files_under(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else if let Ok(bytes) = std::fs::read(&path) {
            found.push((path.display().to_string(), bytes));
        }
    }
    found
}

/// Whether `haystack` holds `needle`.
fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// Within 10 seconds of `noos expose` exiting on one node, a member lists the name; within 10
/// seconds of `noos unexpose` exiting, it doesn't. Both ways: a member's names reach this node, and
/// this node's reach the member.
#[test]
fn names_reach_members_within_10_seconds_of_expose_and_unexpose() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let member = nodes.inviter.id();
    let port = free_port();

    nodes.inviter.node().expose_tcp("web", &tcp(port));
    until_services(&mut nodes.run, &listing(&[("web", &[member])]));

    nodes.inviter.node().unexpose("web");
    until_services(&mut nodes.run, "");

    stdout_of(&mut nodes.run, &["expose", "api", &tcp(port)]);
    wait_until("the member to list this node's name", || {
        lists(nodes.inviter.node(), "api", this)
    });

    stdout_of(&mut nodes.run, &["unexpose", "api"]);
    wait_until("the member to stop listing this node's name", || {
        !lists(nodes.inviter.node(), "api", this)
    });
}

/// A node gives its members the names it exposes, and not their paths or addresses: neither
/// `noos services` nor anything in the data folder of the node that received them holds them.
#[test]
fn names_are_given_without_their_paths_or_addresses() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let member = nodes.inviter.id();
    let (ours, theirs) = (tcp(free_port()), tcp(free_port()));
    // Only Unix adds a socket's path to it.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut addresses = vec![theirs.clone()];

    nodes.inviter.node().expose_tcp("web", &theirs);
    #[cfg(unix)]
    {
        // Nothing need be there: exposing a path only records it.
        let path = std::env::temp_dir().join("their-secret-place.sock");
        nodes.inviter.node().expose("db", &path);
        addresses.push(path.display().to_string());
    }
    stdout_of(&mut nodes.run, &["expose", "api", &ours]);

    let (ours_by, theirs_by) = ([this], [member]);
    let mut expected: Vec<(&str, &[NodeId])> = vec![("api", &ours_by), ("web", &theirs_by)];
    if cfg!(unix) {
        expected.insert(1, ("db", &theirs_by));
    }
    until_services(&mut nodes.run, &listing(&expected));
    wait_until("the member to list this node's name", || {
        lists(nodes.inviter.node(), "api", this)
    });

    let shown = services(&mut nodes.run);
    for address in &addresses {
        assert!(!shown.contains(address.as_str()), "{shown}");
        for (file, bytes) in files_under(&nodes.run.config().data_dir) {
            assert!(!holds(&bytes, address), "{file} holds {address}");
        }
    }
    for (file, bytes) in files_under(&nodes.inviter.config().data_dir) {
        assert!(!holds(&bytes, &ours), "{file} holds {ours}");
    }
}

/// `noos services` prints one line per name exposed anywhere in the network, this node's
/// included, ordered by name: the name, padded to the longest name's length plus two, then the
/// IDs of the nodes that expose it, separated by single spaces and ordered by node ID.
#[test]
fn services_lists_each_name_with_the_nodes_that_expose_it() {
    let mut nodes = TwoNodes::start();
    let second = Member::join(&nodes.inviter);
    let this = nodes.this();
    let first = nodes.inviter.id();
    let address = tcp(free_port());
    wait_until("the second member to list this node", || {
        listed(&network(second.node.config())).contains(&this)
    });

    stdout_of(&mut nodes.run, &["expose", "web", &address]);
    stdout_of(&mut nodes.run, &["expose", "api", &address]);
    nodes.inviter.node().expose_tcp("web", &address);
    nodes.inviter.node().expose_tcp("db", &address);
    second.node.expose_tcp("web", &address);
    second.node.expose_tcp("a-much-longer-name", &address);

    until_services(
        &mut nodes.run,
        &listing(&[
            ("a-much-longer-name", &[second.id()]),
            ("api", &[this]),
            ("db", &[first]),
            ("web", &[this, first, second.id()]),
        ]),
    );
}

/// With no names exposed anywhere, `noos services` prints nothing.
#[test]
fn with_no_names_services_prints_nothing() {
    let mut nodes = TwoNodes::start();

    let output = run(&mut nodes.run, &["services"]);
    assert!(output.status.success());
    assert_eq!(output.stdout, b"");
    assert_eq!(output.stderr, b"");
}

/// `noos services` starts a node that isn't running, as `noos exposed` does, and lists the names
/// it exposes.
#[test]
fn services_starts_the_node_like_exposed() {
    let mut run = Noos::new();
    stdout_of(&mut run, &["expose", "web", "tcp:127.0.0.1:1"]);
    let this = node_id(run.config());
    stdout_of(&mut run, &["stop"]);
    assert!(!node_running(run.config()));

    assert_eq!(services(&mut run), listing(&[("web", &[this])]));
    assert!(
        node_running(run.config()),
        "`noos services` started the node"
    );
}

/// A member this node can't reach is still listed with the names it last gave, also after this
/// node restarts.
#[test]
fn a_member_that_cannot_be_reached_is_listed_with_the_names_it_last_gave() {
    let mut nodes = TwoNodes::start();
    let second = Member::join(&nodes.inviter);
    let gone = second.id();
    second.node.expose_tcp("web", &tcp(free_port()));
    second.node.expose_tcp("db", &tcp(free_port()));
    let expected = listing(&[("db", &[gone]), ("web", &[gone])]);
    until_services(&mut nodes.run, &expected);

    drop(second);

    assert_eq!(services(&mut nodes.run), expected);
    stdout_of(&mut nodes.run, &["stop"]);
    assert_eq!(services(&mut nodes.run), expected, "after a restart");
}

/// A member that leaves the network is no longer listed, nor are its names.
#[test]
fn a_member_that_leaves_is_no_longer_listed() {
    let mut nodes = TwoNodes::start();
    let second = Member::join(&nodes.inviter);
    second.node.expose_tcp("web", &tcp(free_port()));
    until_services(&mut nodes.run, &listing(&[("web", &[second.id()])]));

    second.node.leave();

    until_services(&mut nodes.run, "");
}

/// A member removed from the network is no longer listed, nor are its names, as soon as
/// `noos remove` exits.
#[test]
fn a_removed_member_is_no_longer_listed() {
    let mut nodes = TwoNodes::start();
    let second = Member::join(&nodes.inviter);
    second.node.expose_tcp("web", &tcp(free_port()));
    until_services(&mut nodes.run, &listing(&[("web", &[second.id()])]));

    stdout_of(&mut nodes.run, &["remove", &second.id().to_string()]);

    assert_eq!(services(&mut nodes.run), "");
}

/// `noos forward <NAME> <PATH>` works as `noos forward <NODE_ID>:<NAME> <PATH>` does: bytes pass
/// both ways, and it prints nothing while it works.
#[test]
fn forward_by_name_carries_bytes_and_prints_nothing() {
    let mut nodes = TwoNodes::start();
    let port = free_port();
    let _server = Labelled::serve(port, "member");
    nodes.inviter.node().expose_tcp("web", &tcp(port));
    until_services(&mut nodes.run, &listing(&[("web", &[nodes.inviter.id()])]));

    let local = free_port();
    let (running, mut stream) = forward_name(&mut nodes.run, "web", local);

    assert_eq!(label(&mut stream), "member");
    echoes(&mut stream, b"hello");
    let mut second = connect(v4(local));
    assert_eq!(label(&mut second), "member");
    echoes(&mut second, b"second");
    echoes(&mut stream, b"first again");
    drop((stream, second));

    stop_quietly(running);
}

/// A connection goes to this node when it exposes the name, rather than to a member that does.
#[test]
fn forward_by_name_uses_this_node_when_it_exposes_the_name() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let (ours, theirs) = (free_port(), free_port());
    let _ours = Labelled::serve(ours, "this node");
    let _theirs = Labelled::serve(theirs, "member");
    nodes.inviter.node().expose_tcp("web", &tcp(theirs));
    stdout_of(&mut nodes.run, &["expose", "web", &tcp(ours)]);
    until_services(
        &mut nodes.run,
        &listing(&[("web", &[this, nodes.inviter.id()])]),
    );

    let (running, mut stream) = forward_name(&mut nodes.run, "web", free_port());

    assert_eq!(label(&mut stream), "this node");
    drop(stream);
    stop_quietly(running);
}

/// A node in no network forwards a name it exposes itself.
#[test]
fn forward_by_name_uses_this_node_outside_a_network() {
    let port = free_port();
    let _server = Labelled::serve(port, "this node");
    let mut run = Noos::new();
    stdout_of(&mut run, &["expose", "web", &tcp(port)]);

    let (running, mut stream) = forward_name(&mut run, "web", free_port());

    assert_eq!(label(&mut stream), "this node");
    echoes(&mut stream, b"to myself");
    drop(stream);
    stop_quietly(running);
}

/// When this node doesn't expose the name, a connection goes to the members that do, by node ID:
/// the first of them.
#[test]
fn forward_by_name_uses_the_members_that_expose_it_by_node_id() {
    let mut nodes = TwoNodes::start();
    let second = Member::join(&nodes.inviter);
    let (inviter_port, second_port) = (free_port(), free_port());
    let _first = Labelled::serve(inviter_port, "inviter");
    let _second = Labelled::serve(second_port, "second");
    nodes.inviter.node().expose_tcp("web", &tcp(inviter_port));
    second.node.expose_tcp("web", &tcp(second_port));
    until_services(
        &mut nodes.run,
        &listing(&[("web", &[nodes.inviter.id(), second.id()])]),
    );

    let (running, mut stream) = forward_name(&mut nodes.run, "web", free_port());

    let expected = if nodes.inviter.id() < second.id() {
        "inviter"
    } else {
        "second"
    };
    assert_eq!(label(&mut stream), expected);
    drop(stream);
    stop_quietly(running);
}

/// A member that can't be reached is skipped for the next one that exposes the name.
#[test]
fn forward_by_name_tries_the_next_member_when_one_cannot_be_reached() {
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    // A node of the test's own, so it gives up on a member sooner than a person's would.
    let node = LocalNode::in_dir_with(&home, |config| {
        config.ping_limit = Duration::from_secs(2);
    });
    node.join(&inviter);
    let mut run = Noos::in_dir(&home);
    let mut members = vec![Member::join(&inviter), Member::join(&inviter)];
    members.sort_by_key(Member::id);
    let (first_port, second_port) = (free_port(), free_port());
    let _first = Labelled::serve(first_port, "first");
    let _second = Labelled::serve(second_port, "second");
    members[0].node.expose_tcp("web", &tcp(first_port));
    members[1].node.expose_tcp("web", &tcp(second_port));
    let ids = [members[0].id(), members[1].id()];
    until_services(&mut run, &listing(&[("web", &ids)]));

    // The first by node ID goes away, and is still listed with the name it gave.
    drop(members.remove(0));
    assert_eq!(services(&mut run), listing(&[("web", &ids)]));

    let (running, mut stream) = forward_name(&mut run, "web", free_port());

    assert_eq!(label(&mut stream), "second");
    drop(stream);
    stop_quietly(running);
}

/// A member that doesn't accept the connection, because nothing listens where it exposed the
/// name, is skipped for the next one that exposes it.
#[test]
fn forward_by_name_tries_the_next_member_when_one_does_not_accept() {
    let mut nodes = TwoNodes::start();
    let second = Member::join(&nodes.inviter);
    let mut members = [
        (nodes.inviter.id(), nodes.inviter.node()),
        (second.id(), &second.node),
    ];
    members.sort_by_key(|(id, _)| *id);
    let port = free_port();
    let _server = Labelled::serve(port, "second");
    // Nothing listens at the first's.
    members[0].1.expose_tcp("web", &tcp(free_port()));
    members[1].1.expose_tcp("web", &tcp(port));
    until_services(
        &mut nodes.run,
        &listing(&[("web", &[members[0].0, members[1].0])]),
    );

    let (running, mut stream) = forward_name(&mut nodes.run, "web", free_port());

    assert_eq!(label(&mut stream), "second");
    drop(stream);
    stop_quietly(running);
}

/// When this node exposes the name and doesn't accept the connection, a member that exposes it
/// is tried next.
#[test]
fn forward_by_name_tries_the_members_when_this_node_does_not_accept() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let port = free_port();
    let _server = Labelled::serve(port, "member");
    nodes.inviter.node().expose_tcp("web", &tcp(port));
    // Nothing listens at this node's.
    stdout_of(&mut nodes.run, &["expose", "web", &tcp(free_port())]);
    until_services(
        &mut nodes.run,
        &listing(&[("web", &[this, nodes.inviter.id()])]),
    );

    let (running, mut stream) = forward_name(&mut nodes.run, "web", free_port());

    assert_eq!(label(&mut stream), "member");
    drop(stream);
    stop_quietly(running);
}

/// When no node exposes the name, each connection is closed without any bytes, `noos forward`
/// says `noos: no node serves <NAME>`, and keeps running.
#[test]
fn a_connection_no_node_serves_is_closed_and_reported() {
    let mut nodes = TwoNodes::start();
    let local = free_port();

    let (mut running, first) = forward_name(&mut nodes.run, "web", local);

    refused(&mut running, first, "noos: no node serves web");
    refused(&mut running, connect(v4(local)), "noos: no node serves web");
}

/// When none of the nodes that expose the name accepts the connection, it is closed and reported
/// the same way.
#[test]
fn a_connection_no_node_accepts_is_closed_and_reported() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    nodes.inviter.node().expose_tcp("web", &tcp(free_port()));
    stdout_of(&mut nodes.run, &["expose", "web", &tcp(free_port())]);
    until_services(
        &mut nodes.run,
        &listing(&[("web", &[this, nodes.inviter.id()])]),
    );

    let (mut running, first) = forward_name(&mut nodes.run, "web", free_port());

    refused(&mut running, first, "noos: no node serves web");
}

/// `noos forward <NAME> <PATH>` starts when no node exposes the name yet, and uses the nodes that
/// expose it as each connection arrives.
#[test]
fn forward_by_name_starts_before_any_node_exposes_the_name() {
    let mut nodes = TwoNodes::start();
    let local = free_port();
    let (mut running, first) = forward_name(&mut nodes.run, "web", local);
    refused(&mut running, first, "noos: no node serves web");

    let port = free_port();
    let _server = Labelled::serve(port, "member");
    nodes.inviter.node().expose_tcp("web", &tcp(port));
    until_services(&mut nodes.run, &listing(&[("web", &[nodes.inviter.id()])]));

    let mut stream = connect(v4(local));
    assert_eq!(label(&mut stream), "member");
    echoes(&mut stream, b"now it's there");
    drop(stream);
    stop_quietly(running);
}

/// A member on a release from before this feature gives no names, though it exposes some: it
/// isn't listed, and isn't forwarded to by name. It still joins, is listed by `noos net`, and
/// answers `noos ping`.
#[test]
fn a_member_on_an_older_release_gives_no_names() {
    let mut nodes = TwoNodes::start();
    // A node that doesn't give its names, as noos 0.1.15 and earlier don't.
    let old = Member::join_with(&nodes.inviter, |config| config.share_services = false);
    let port = free_port();
    let _server = Labelled::serve(port, "old");
    old.node.expose_tcp("web", &tcp(port));
    // A member on this release, whose names show that names have had time to arrive.
    nodes.inviter.node().expose_tcp("db", &tcp(free_port()));
    let this = nodes.this();
    wait_until("the older member to list this node", || {
        listed(&network(old.node.config())).contains(&this)
    });
    until_services(&mut nodes.run, &listing(&[("db", &[nodes.inviter.id()])]));
    thread::sleep(Duration::from_secs(3));
    assert_eq!(
        services(&mut nodes.run),
        listing(&[("db", &[nodes.inviter.id()])])
    );

    let (mut running, first) = forward_name(&mut nodes.run, "web", free_port());
    refused(&mut running, first, "noos: no node serves web");
    drop(running);

    assert!(stdout_of(&mut nodes.run, &["net"]).contains(&old.id().to_string()));
    stdout_of(&mut nodes.run, &["ping", &old.id().to_string()]);
}

/// A name alone that isn't a valid name is a usage error, exit 2, before a node is started.
#[test]
fn forward_by_a_name_that_is_not_valid_is_a_usage_error() {
    let mut noos = Noos::new();
    let output = run(&mut noos, &["forward", "Web", "tcp:127.0.0.1:1"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.starts_with("error: invalid value"), "{stderr}");
    assert!(!node_running(noos.config()));
}
