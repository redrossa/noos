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
    panic::{self, AssertUnwindSafe},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use noos_node::{Client, NodeId};
use tempfile::TempDir;

use crate::common::{
    Inviter, LocalNode, Noos, Running, block_on, joined_node, listed, network, node_id,
    node_running, wait_until,
};
use crate::tcp::{connect, echoes, first_connection, free_port, refused, stop_quietly, v4};

/// How long a test waits for bytes to arrive.
const WAIT: Duration = Duration::from_secs(10);

/// How long [`until_member`] waits for this node to list a member: the 10 seconds the spec
/// conventions give anything one node causes on another.
const MEMBER_WAIT: Duration = Duration::from_secs(10);

/// How long [`until_member`] waits between asking this node for its network.
const MEMBER_POLL: Duration = Duration::from_millis(50);

/// A TCP server that says its label, then a newline, to each connection, and then echoes it.
///
/// Dropping it stops it.
pub(crate) struct Labelled {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Labelled {
    /// A server on 127.0.0.1:`port` saying `label`.
    pub(crate) fn serve(port: u16, label: &'static str) -> Self {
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
pub(crate) fn tcp(port: u16) -> String {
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
pub(crate) fn services(noos: &mut Noos) -> String {
    stdout_of(noos, &["services"])
}

/// `noos services`' output for `entries`, in the order given: each name padded with spaces to
/// the longest name's length plus two, then its port, or `-` for none, padded to the longest of
/// those plus two, then the node ID that exposes it, or the IDs of several, ordered by node ID.
pub(crate) fn listing(entries: &[(&str, Option<u16>, &[NodeId])]) -> String {
    use std::fmt::Write as _;
    let port_text =
        |port: &Option<u16>| port.map_or_else(|| "-".to_owned(), |port| port.to_string());
    let width = entries
        .iter()
        .map(|(name, _, _)| name.len())
        .max()
        .unwrap_or(0)
        + 2;
    let port_width = entries
        .iter()
        .map(|(_, port, _)| port_text(port).len())
        .max()
        .unwrap_or(0)
        + 2;
    entries
        .iter()
        .fold(String::new(), |mut text, (name, port, nodes)| {
            let mut nodes = nodes.to_vec();
            nodes.sort();
            let nodes: Vec<String> = nodes.iter().map(NodeId::to_string).collect();
            let port = port_text(port);
            let _ = writeln!(text, "{name:width$}{port:port_width$}{}", nodes.join(" "));
            text
        })
}

/// Wait up to 10 seconds for `noos services` to print `expected`, and fail with what it printed
/// last if it never does.
pub(crate) fn until_services(noos: &mut Noos, expected: &str) {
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

/// Run `noos ping <member>` on `noos`'s node, and expect it to exit 0 and say nothing on stderr,
/// so that from then on this node and `member` hold a connection to each other, for the 30 seconds
/// either keeps one nobody uses.
///
/// What either then tells the other, such as a join the inviter admitted or the member's own
/// leave, is one message on that connection. Without it, the node telling has to dial first, with
/// a handshake, a hello and a sync with a record write on each side, all within the 5 seconds it
/// gives one member to take an announcement or a leave, which a busy machine doesn't always
/// finish: the other node is then never told, and nothing else tells it within the 10 seconds a
/// test waits. The ping is bounded by the node's own 10 second ping limit instead.
pub(crate) fn reach(noos: &mut Noos, member: NodeId) {
    stdout_of(noos, &["ping", &member.to_string()]);
}

/// Wait up to 10 seconds for `noos`'s node to list `member` in its network, as `noos net` does,
/// and fail with `timed out waiting for this node to list <member>` if it never does.
///
/// A node doesn't count a member it hasn't heard joined as one, and takes nothing from it: a test
/// that expects `noos services` to show a member's names waits for this first, so that the 10
/// seconds it gives the names to arrive start once the member can give them.
///
/// The 10 seconds are one deadline: each time this asks the node for its network, it waits for
/// the answer only as long as the deadline leaves, so a node that is slow to answer, or not
/// running, can't stretch the wait past it.
pub(crate) fn until_member(noos: &Noos, member: NodeId) {
    let deadline = Instant::now() + MEMBER_WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "timed out waiting for this node to list {member}"
        );
        // The timer belongs to the runtime `block_on` makes, so it is made inside it.
        let answer = block_on(async {
            tokio::time::timeout(left, async {
                let mut client = Client::connect(noos.config()).await?;
                client.network().await
            })
            .await
        });
        if let Ok(Ok(network)) = answer
            && listed(&network).contains(&member)
        {
            return;
        }
        thread::sleep(MEMBER_POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

/// Run `noos forward <name> tcp:127.0.0.1:<port>`, wait until it accepts connections there, and
/// return it with that first connection, which is joined like any other.
fn forward_name(noos: &mut Noos, name: &str, port: u16) -> (Running, TcpStream) {
    let running = noos
        .reset_args()
        .args(["forward", name, &tcp(port)])
        .spawn();

    (running, first_connection(v4(port), TcpStream::connect))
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
pub(crate) struct Member {
    pub(crate) node: LocalNode,
    _home: TempDir,
}

impl Member {
    pub(crate) fn join(inviter: &Inviter) -> Self {
        Self::join_with(inviter, |_| ())
    }

    pub(crate) fn join_with(
        inviter: &Inviter,
        change: impl FnOnce(&mut noos_node::Config),
    ) -> Self {
        let home = tempfile::tempdir().expect("a member's NOOS_HOME");
        let node = LocalNode::in_dir_with(&home, change);
        node.join(inviter);
        Self { node, _home: home }
    }

    pub(crate) fn id(&self) -> NodeId {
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
    until_services(&mut nodes.run, &listing(&[("web", Some(port), &[member])]));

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
    let (our_port, their_port) = (free_port(), free_port());
    let (ours, theirs) = (tcp(our_port), tcp(their_port));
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
    let mut expected: Vec<(&str, Option<u16>, &[NodeId])> = vec![
        ("api", Some(our_port), &ours_by),
        ("web", Some(their_port), &theirs_by),
    ];
    if cfg!(unix) {
        expected.insert(1, ("db", None, &theirs_by));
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
/// included, ordered by name: the name, padded to the longest name's length plus two, then the ID
/// of the node that exposes it, the one that exposed it last.
#[test]
fn services_lists_each_name_with_the_node_that_exposed_it_last() {
    let mut nodes = TwoNodes::start();
    let second = Member::join(&nodes.inviter);
    let this = nodes.this();
    let first = nodes.inviter.id();
    let port = free_port();
    let address = tcp(port);
    wait_until("the second member to list this node", || {
        listed(&network(second.node.config())).contains(&this)
    });

    stdout_of(&mut nodes.run, &["expose", "web", &address]);
    stdout_of(&mut nodes.run, &["expose", "api", &address]);
    thread::sleep(Duration::from_millis(5));
    nodes.inviter.node().expose_tcp("web", &address);
    nodes.inviter.node().expose_tcp("db", &address);
    thread::sleep(Duration::from_millis(5));
    second.node.expose_tcp("web", &address);
    second.node.expose_tcp("a-much-longer-name", &address);

    until_services(
        &mut nodes.run,
        &listing(&[
            ("a-much-longer-name", Some(port), &[second.id()]),
            ("api", Some(port), &[this]),
            ("db", Some(port), &[first]),
            ("web", Some(port), &[second.id()]),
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

    assert_eq!(services(&mut run), listing(&[("web", Some(1), &[this])]));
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
    let (web, db) = (free_port(), free_port());
    second.node.expose_tcp("web", &tcp(web));
    second.node.expose_tcp("db", &tcp(db));
    let expected = listing(&[("db", Some(db), &[gone]), ("web", Some(web), &[gone])]);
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
    // The inviter tells this node of the join on a connection the two hold.
    reach(&mut nodes.run, nodes.inviter.id());
    let second = Member::join(&nodes.inviter);
    until_member(&nodes.run, second.id());
    let port = free_port();
    second.node.expose_tcp("web", &tcp(port));
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(port), &[second.id()])]),
    );
    // The member tells this node it leaves on a connection the two hold.
    reach(&mut nodes.run, second.id());

    second.node.leave();

    until_services(&mut nodes.run, "");
}

/// A member removed from the network is no longer listed, nor are its names, as soon as
/// `noos remove` exits.
#[test]
fn a_removed_member_is_no_longer_listed() {
    let mut nodes = TwoNodes::start();
    let second = Member::join(&nodes.inviter);
    let port = free_port();
    second.node.expose_tcp("web", &tcp(port));
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(port), &[second.id()])]),
    );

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
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(port), &[nodes.inviter.id()])]),
    );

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

/// A connection goes to the node that exposed the name last, this node or a member.
#[test]
fn forward_by_name_uses_the_node_that_exposed_the_name_last() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let (ours, theirs) = (free_port(), free_port());
    let _ours = Labelled::serve(ours, "this node");
    let _theirs = Labelled::serve(theirs, "member");
    nodes.inviter.node().expose_tcp("web", &tcp(theirs));
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(theirs), &[nodes.inviter.id()])]),
    );
    stdout_of(&mut nodes.run, &["expose", "web", &tcp(ours)]);
    until_services(&mut nodes.run, &listing(&[("web", Some(ours), &[this])]));

    let local = free_port();
    let (running, mut stream) = forward_name(&mut nodes.run, "web", local);
    assert_eq!(label(&mut stream), "this node");
    drop(stream);

    nodes.inviter.node().expose_tcp("web", &tcp(theirs));
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(theirs), &[nodes.inviter.id()])]),
    );
    let mut stream = connect(v4(local));
    assert_eq!(label(&mut stream), "member");
    drop(stream);
    stop_quietly(running);
}

/// Exposing a name a member exposes takes it over, printing nothing: every member lists only
/// this node for it.
#[test]
fn exposing_a_name_a_member_exposes_takes_it_over_and_prints_nothing() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let member = nodes.inviter.id();
    let (theirs, ours) = (free_port(), free_port());
    nodes.inviter.node().expose_tcp("web", &tcp(theirs));
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(theirs), &[member])]),
    );

    assert_eq!(
        stdout_of(&mut nodes.run, &["expose", "web", &tcp(ours)]),
        ""
    );

    until_services(&mut nodes.run, &listing(&[("web", Some(ours), &[this])]));
    wait_until("the member to list only this node's web", || {
        lists(nodes.inviter.node(), "web", this) && !lists(nodes.inviter.node(), "web", member)
    });
}

/// A connection already open to the node a name was taken from stays open, while new ones go to
/// the node that took it.
#[test]
fn a_connection_open_to_the_node_a_name_was_taken_from_stays_open() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let (ours, theirs) = (free_port(), free_port());
    let _ours = Labelled::serve(ours, "this node");
    let _theirs = Labelled::serve(theirs, "member");
    nodes.inviter.node().expose_tcp("web", &tcp(theirs));
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(theirs), &[nodes.inviter.id()])]),
    );
    let local = free_port();
    let (running, mut open) = forward_name(&mut nodes.run, "web", local);
    assert_eq!(label(&mut open), "member");

    stdout_of(&mut nodes.run, &["expose", "web", &tcp(ours)]);
    until_services(&mut nodes.run, &listing(&[("web", Some(ours), &[this])]));

    echoes(&mut open, b"still open");
    let mut new = connect(v4(local));
    assert_eq!(label(&mut new), "this node");
    echoes(&mut open, b"and still open");
    drop((open, new));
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

/// When the node that exposes the name can't be reached, the connection is closed without any
/// bytes and `noos: no node serves <NAME>` printed.
#[test]
fn forward_by_name_reports_the_node_that_exposes_it_when_it_cannot_be_reached() {
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    // A node of the test's own, so it gives up on a member sooner than a person's would.
    let node = LocalNode::in_dir_with(&home, |config| {
        config.ping_limit = Duration::from_secs(2);
    });
    node.join(&inviter);
    let mut run = Noos::in_dir(&home);
    let member = Member::join(&inviter);
    let port = free_port();
    let _server = Labelled::serve(port, "member");
    member.node.expose_tcp("web", &tcp(port));
    let gone = member.id();
    until_services(&mut run, &listing(&[("web", Some(port), &[gone])]));

    // It goes away, and is still listed with the name it gave.
    drop(member);
    assert_eq!(services(&mut run), listing(&[("web", Some(port), &[gone])]));

    let (mut running, first) = forward_name(&mut run, "web", free_port());

    refused(&mut running, first, "noos: no node serves web");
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

/// Members on the previous release that expose the same name, and no newer member, are all
/// listed, and a connection tries them in turn by node ID, passing over one that doesn't accept
/// it, as before.
#[test]
fn forward_by_name_tries_each_previous_release_member_in_turn() {
    let mut nodes = TwoNodes::start();
    let old = |inviter: &Inviter| {
        Member::join_with(inviter, |config| {
            config.withhold(noos_node::Shared::ExposureTimes);
        })
    };
    // The inviter tells this node of each join on a connection the two hold.
    reach(&mut nodes.run, nodes.inviter.id());
    let mut members = [old(&nodes.inviter), old(&nodes.inviter)];
    members.sort_by_key(Member::id);
    for member in &members {
        until_member(&nodes.run, member.id());
    }
    let port = free_port();
    let _server = Labelled::serve(port, "second");
    // Nothing listens at the first's.
    members[0].node.expose_tcp("web", &tcp(free_port()));
    members[1].node.expose_tcp("web", &tcp(port));
    until_services(
        &mut nodes.run,
        &listing(&[("web", None, &[members[0].id(), members[1].id()])]),
    );

    let (running, mut stream) = forward_name(&mut nodes.run, "web", free_port());

    assert_eq!(label(&mut stream), "second");
    drop(stream);
    stop_quietly(running);
}

/// When the node that exposes the name doesn't accept the connection, it is closed and reported
/// the same way.
#[test]
fn a_connection_no_node_accepts_is_closed_and_reported() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let (theirs, ours) = (free_port(), free_port());
    nodes.inviter.node().expose_tcp("web", &tcp(theirs));
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(theirs), &[nodes.inviter.id()])]),
    );
    // Nothing listens at this node's, which takes the name over.
    stdout_of(&mut nodes.run, &["expose", "web", &tcp(ours)]);
    until_services(&mut nodes.run, &listing(&[("web", Some(ours), &[this])]));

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
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(port), &[nodes.inviter.id()])]),
    );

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
    let old = Member::join_with(&nodes.inviter, |config| {
        config.withhold(noos_node::Shared::Services);
    });
    let port = free_port();
    let _server = Labelled::serve(port, "old");
    old.node.expose_tcp("web", &tcp(port));
    // A member on this release, whose names show that names have had time to arrive.
    let db = free_port();
    nodes.inviter.node().expose_tcp("db", &tcp(db));
    let this = nodes.this();
    wait_until("the older member to list this node", || {
        listed(&network(old.node.config())).contains(&this)
    });
    let expected = listing(&[("db", Some(db), &[nodes.inviter.id()])]);
    until_services(&mut nodes.run, &expected);
    thread::sleep(Duration::from_secs(3));
    assert_eq!(services(&mut nodes.run), expected);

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

/// A member that stands in for one on the previous release, which gives its names without ports.
fn previous_release_member(inviter: &Inviter) -> Member {
    Member::join_with(inviter, |config| {
        config.withhold(noos_node::Shared::ExposureTimes);
    })
}

/// The port and nodes `node` lists for `name`, or `None` when it doesn't list it.
fn port_listed(node: &LocalNode, name: &str) -> Option<(Option<u16>, Vec<NodeId>)> {
    node.services()
        .into_iter()
        .find(|service| service.name.as_str() == name)
        .map(|service| (service.port, service.nodes))
}

/// `noos services` prints after each name, padded with spaces to the longest name's length plus
/// two, its port or `-`, padded with spaces to the longest of those plus two, then the IDs of the
/// nodes that expose it.
#[test]
fn services_prints_each_names_port_or_a_dash_between_the_name_and_the_nodes() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let old = previous_release_member(&nodes.inviter);
    stdout_of(&mut nodes.run, &["expose", "web", "tcp:127.0.0.1:6789"]);
    stdout_of(
        &mut nodes.run,
        &["expose", "a-much-longer-name", "tcp:[::1]:1"],
    );
    old.node.expose_tcp("db", "tcp:localhost:22");

    let old = old.id();
    until_services(
        &mut nodes.run,
        &format!(
            "a-much-longer-name  1     {this}\n\
             db                  -     {old}\n\
             web                 6789  {this}\n"
        ),
    );
}

/// With only names that have no port, the port column is `-` padded to three.
#[test]
fn services_pads_a_column_of_dashes_to_three() {
    let mut nodes = TwoNodes::start();
    let old = previous_release_member(&nodes.inviter);
    old.node.expose_tcp("web", "tcp:127.0.0.1:6789");

    until_services(&mut nodes.run, &format!("web  -  {}\n", old.id()));
}

/// `noos services` shows the port of a TCP address whatever its host, and a name this node
/// exposes again with its new port. A Unix socket's path has no port, even one that looks like a
/// TCP address.
#[test]
fn services_shows_the_port_of_the_address_a_name_is_exposed_at_now() {
    let mut run = Noos::new();
    stdout_of(&mut run, &["expose", "web", "tcp:203.0.113.77:6789"]);
    let this = node_id(run.config());
    assert_eq!(services(&mut run), listing(&[("web", Some(6789), &[this])]));

    stdout_of(&mut run, &["expose", "web", "tcp:127.0.0.1:80"]);
    assert_eq!(services(&mut run), listing(&[("web", Some(80), &[this])]));

    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("tcp:127.0.0.1:6000");
        stdout_of(
            &mut run,
            &["expose", "web", path.to_str().expect("a UTF-8 path")],
        );
        assert_eq!(services(&mut run), listing(&[("web", None, &[this])]));
    }
}

/// Every member learns a name's port, and each change to it, within 10 seconds of the `noos
/// expose` that sets it exiting: both ways.
#[test]
fn a_names_port_and_each_change_to_it_reach_members_within_10_seconds() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let member = nodes.inviter.id();

    nodes.inviter.node().expose_tcp("web", "tcp:127.0.0.1:6789");
    until_services(&mut nodes.run, &listing(&[("web", Some(6789), &[member])]));

    nodes.inviter.node().expose_tcp("web", "tcp:[::1]:7000");
    until_services(&mut nodes.run, &listing(&[("web", Some(7000), &[member])]));

    #[cfg(unix)]
    {
        let path = std::env::temp_dir().join("web-7001.sock");
        nodes.inviter.node().expose("web", &path);
        until_services(&mut nodes.run, &listing(&[("web", None, &[member])]));
    }

    stdout_of(&mut nodes.run, &["expose", "api", "tcp:127.0.0.1:8443"]);
    wait_until("the member to list this node's api with its port", || {
        port_listed(nodes.inviter.node(), "api") == Some((Some(8443), vec![this]))
    });
    stdout_of(&mut nodes.run, &["expose", "api", "tcp:localhost:9443"]);
    wait_until(
        "the member to list this node's api with its new port",
        || port_listed(nodes.inviter.node(), "api") == Some((Some(9443), vec![this])),
    );
}

/// A name exposed by a member on the previous release, which gives no ports, is shown with `-`.
/// When a member on this release exposes it too, that member's port is shown, and once it
/// unexposes it, `-` again.
#[test]
fn a_previous_release_members_names_are_shown_with_a_dash() {
    let mut nodes = TwoNodes::start();
    let newer = nodes.inviter.id();
    let old = previous_release_member(&nodes.inviter);
    old.node.expose_tcp("web", "tcp:127.0.0.1:7001");
    until_services(&mut nodes.run, &listing(&[("web", None, &[old.id()])]));

    nodes.inviter.node().expose_tcp("web", "tcp:127.0.0.1:7002");
    until_services(&mut nodes.run, &listing(&[("web", Some(7002), &[newer])]));

    nodes.inviter.node().unexpose("web");
    until_services(&mut nodes.run, &listing(&[("web", None, &[old.id()])]));
}

/// Once [`reach`] returns, this node and the member hold a connection to each other.
#[test]
fn reach_leaves_this_node_and_the_member_holding_a_connection() {
    let mut nodes = TwoNodes::start();
    let (this, member) = (nodes.this(), nodes.inviter.id());

    reach(&mut nodes.run, member);

    let ours = network(nodes.run.config());
    assert!(
        ours.member(member)
            .is_some_and(|member| member.connection.is_some()),
        "this node holds a connection to the member: {ours:?}"
    );
    let theirs = network(nodes.inviter.config());
    assert!(
        theirs
            .member(this)
            .is_some_and(|member| member.connection.is_some()),
        "the member holds a connection to this node: {theirs:?}"
    );
}

/// Once this node has [reached](reach) the inviter, it lists a member that joins as soon as the
/// join returns: the inviter told it on the connection the two hold.
#[test]
fn a_join_after_this_node_reached_the_inviter_is_listed_when_it_returns() {
    let mut nodes = TwoNodes::start();
    reach(&mut nodes.run, nodes.inviter.id());

    let second = Member::join(&nodes.inviter);

    let ours = network(nodes.run.config());
    assert!(ours.is_member(second.id()), "{ours:?}");
}

/// [`until_member`] returns once this node lists the member, and not before.
#[test]
fn until_member_returns_once_this_node_lists_the_member() {
    let mut nodes = TwoNodes::start();
    // The inviter tells this node of the join on a connection the two hold.
    reach(&mut nodes.run, nodes.inviter.id());
    let second = Member::join(&nodes.inviter);

    until_member(&nodes.run, second.id());

    assert!(listed(&network(nodes.run.config())).contains(&second.id()));
}

/// [`until_member`] fails, naming the node, when this node doesn't list it within 10 seconds.
#[test]
#[should_panic(expected = "timed out waiting for this node to list ")]
fn until_member_fails_for_a_node_this_node_never_lists() {
    let nodes = TwoNodes::start();
    let stranger = LocalNode::spawn();

    until_member(&nodes.run, stranger.id());
}

/// [`until_member`] gives up within its own 10 seconds, naming the node, when this node never
/// answers at all: what it asks the node counts against those same 10 seconds, rather than
/// starting a wait of its own.
#[test]
fn until_member_gives_up_within_10_seconds_when_this_node_never_answers() {
    // No node runs in this one's `NOOS_HOME`.
    let noos = Noos::new();
    let stranger = LocalNode::spawn();
    let started = Instant::now();

    let failed = panic::catch_unwind(AssertUnwindSafe(|| {
        until_member(&noos, stranger.id());
    }));

    let took = started.elapsed();
    let failure = failed.expect_err("until_member fails when this node never answers");
    let message = failure
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| failure.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(
        message.starts_with("timed out waiting for this node to list "),
        "{message}"
    );
    assert!(took < Duration::from_secs(11), "took {took:?}");
}

/// A member that this node has [reached](reach) has told this node it leaves when its leave
/// returns: this node lists it nowhere.
#[test]
fn a_member_this_node_reached_has_told_it_of_its_leave_when_leave_returns() {
    let mut nodes = TwoNodes::start();
    reach(&mut nodes.run, nodes.inviter.id());
    let second = Member::join(&nodes.inviter);
    until_member(&nodes.run, second.id());
    reach(&mut nodes.run, second.id());

    second.node.leave();

    let ours = network(nodes.run.config());
    assert!(!ours.is_member(second.id()), "{ours:?}");
    assert!(ours.is_member(nodes.inviter.id()), "{ours:?}");
}
