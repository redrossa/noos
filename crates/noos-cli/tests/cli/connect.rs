//! `noos connect <[NODE_ID:]NAME>`: its standard input and output joined to one connection to a
//! socket a node exposes.
//!
//! Each test puts a server of its own behind a name a node exposes, runs `noos connect` with its
//! standard input, output and error in pipes, and writes and reads them the way a program that
//! runs it as its proxy command, such as `ssh`, would. The member is a node inside the test
//! ([`Inviter`], [`LocalNode`]), or this node itself. Every address is a TCP address, so the tests
//! run on Windows too; the Unix socket and SSH tests run on Linux and macOS.

use std::{
    io::{Read, Write},
    process::{Child, ChildStdin, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use noos_node::{NetworkId, NodeId};
use tempfile::TempDir;

use crate::common::{
    Inviter, LocalNode, Noos, STRANGER_HEX, joined_node, node_id, node_running, seed_network_in,
};
use crate::services::{Labelled, Member, listing, services, tcp, until_services};
use crate::tcp::{Server, free_port, read_to_close, v4};

/// How long a test waits for bytes to arrive.
const WAIT: Duration = Duration::from_secs(10);

/// How long a test waits for `noos connect` to exit: well over the 2 seconds the nodes here take
/// to give up on a member that can't be reached, and the time a node takes to start.
const EXIT_WAIT: Duration = Duration::from_secs(30);

/// A megabyte of every byte value in turn: more than any buffer on the way holds, and bytes that
/// aren't text, such as `\r`, `\n`, `\0` and Ctrl+Z, which must pass as they are.
fn megabyte() -> Vec<u8> {
    (0..1 << 20).map(|i: u32| (i % 251) as u8).collect()
}

/// Every byte value once, in order.
fn every_byte() -> Vec<u8> {
    (0..=255).collect()
}

/// A running `noos connect`, with its standard input, output and error in pipes.
///
/// Its standard output is read as it arrives, on a thread of its own, so it never waits for the
/// test to read it. Dropping it kills the process.
struct Connect {
    child: Child,
    /// `None` once the test has ended it.
    stdin: Option<ChildStdin>,
    /// Chunks of standard output; the channel closes when it ends.
    stdout: mpsc::Receiver<Vec<u8>>,
    /// Standard output received and not yet taken by the test.
    pending: Vec<u8>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
}

/// How a `noos connect` ended.
#[derive(Debug)]
struct Finished {
    code: Option<i32>,
    /// What it wrote to standard output that the test hadn't read yet, up to its end.
    stdout: Vec<u8>,
    stderr: String,
}

impl Connect {
    /// Start `noos connect <target>` for `noos`'s node.
    fn start(noos: &mut Noos, target: &str) -> Self {
        noos.reset_args().args(["connect", target]);
        let mut child = noos
            .std_command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start noos connect");

        let mut stdout = child.stdout.take().expect("piped stdout");
        let (chunks, received) = mpsc::channel();
        thread::spawn(move || {
            let mut chunk = vec![0; 64 * 1024];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(read) => {
                        if chunks.send(chunk[..read].to_vec()).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        let mut stderr = child.stderr.take().expect("piped stderr");
        let stderr = thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            bytes
        });

        Self {
            stdin: child.stdin.take(),
            child,
            stdout: received,
            pending: Vec::new(),
            stderr: Some(stderr),
        }
    }

    /// Write `bytes` to its standard input.
    fn write(&mut self, bytes: &[u8]) {
        self.stdin
            .as_mut()
            .expect("standard input not ended yet")
            .write_all(bytes)
            .expect("write to `noos connect`'s standard input");
    }

    /// End its standard input.
    fn end_stdin(&mut self) {
        self.stdin = None;
    }

    /// Wait for at least `len` bytes of standard output to have arrived.
    fn fill(&mut self, len: usize) {
        while self.pending.len() < len {
            match self.stdout.recv_timeout(WAIT) {
                Ok(chunk) => self.pending.extend_from_slice(&chunk),
                Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                    "`noos connect` wrote {} of {len} bytes within {WAIT:?}",
                    self.pending.len()
                ),
                Err(mpsc::RecvTimeoutError::Disconnected) => panic!(
                    "`noos connect`'s standard output ended after {} of {len} bytes: {}",
                    self.pending.len(),
                    self.stderr_so_far()
                ),
            }
        }
    }

    /// The next `len` bytes of its standard output.
    fn read(&mut self, len: usize) -> Vec<u8> {
        self.fill(len);
        self.pending.drain(..len).collect()
    }

    /// The next line of its standard output, without its newline.
    fn line(&mut self) -> String {
        loop {
            if let Some(at) = self.pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=at).collect();
                return String::from_utf8(line[..at].to_vec()).expect("a UTF-8 line");
            }
            let len = self.pending.len() + 1;
            self.fill(len);
        }
    }

    /// Write `bytes` and read the same bytes back, as an echo server answers them.
    fn echoes(&mut self, bytes: &[u8]) {
        self.write(bytes);
        assert!(
            self.read(bytes.len()) == bytes,
            "the bytes came back unchanged"
        );
    }

    /// What it said on stderr, if it has exited; for a failure message.
    fn stderr_so_far(&mut self) -> String {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                let stderr = self
                    .stderr
                    .take()
                    .map(|thread| thread.join().unwrap_or_default());
                format!(
                    "it exited with {status}, saying {:?}",
                    String::from_utf8_lossy(&stderr.unwrap_or_default())
                )
            }
            _ => "it is still running".to_owned(),
        }
    }

    /// Wait for it to exit, which must come within [`EXIT_WAIT`], without ending its standard
    /// input first if the test hasn't.
    fn finish(&mut self) -> Finished {
        let deadline = Instant::now() + EXIT_WAIT;
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("poll noos connect") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                let stderr = self
                    .stderr
                    .take()
                    .map(|thread| thread.join().unwrap_or_default());
                panic!(
                    "`noos connect` did not exit within {EXIT_WAIT:?}; it said {:?}",
                    String::from_utf8_lossy(&stderr.unwrap_or_default())
                );
            }
            thread::sleep(Duration::from_millis(20));
        };

        let mut stdout = std::mem::take(&mut self.pending);
        loop {
            match self.stdout.recv_timeout(WAIT) {
                Ok(chunk) => stdout.extend_from_slice(&chunk),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!("`noos connect` exited and its standard output stayed open")
                }
            }
        }
        let stderr = self
            .stderr
            .take()
            .map(|thread| thread.join().expect("read stderr"))
            .unwrap_or_default();

        Finished {
            code: status.code(),
            stdout,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        }
    }
}

impl Drop for Connect {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Expect `connect` to exit 0, having said nothing and written `rest` after what the test read.
fn exits_0(connect: &mut Connect, rest: &[u8]) {
    let finished = connect.finish();
    assert_eq!(
        finished.code,
        Some(0),
        "`noos connect` exited 0: {finished:?}"
    );
    assert_eq!(finished.stderr, "", "`noos connect` said nothing");
    assert!(
        finished.stdout == rest,
        "`noos connect` wrote {} more bytes, {:?}..., where {} were expected",
        finished.stdout.len(),
        &finished.stdout[..finished.stdout.len().min(64)],
        rest.len(),
    );
}

/// Run `noos connect <target>` with its standard input left open, and expect exit 1, nothing
/// written to standard output, and exactly `error` said.
fn fails_with(noos: &mut Noos, target: &str, error: &str) {
    let mut connect = Connect::start(noos, target);
    let finished = connect.finish();
    assert_eq!(
        finished.code,
        Some(1),
        "`noos connect {target}`: {finished:?}"
    );
    assert_eq!(finished.stderr, error, "`noos connect {target}`");
    assert!(
        finished.stdout.is_empty(),
        "`noos connect {target}` wrote nothing to standard output: {:?}",
        finished.stdout
    );
}

/// Run `noos <args>` and expect it to exit 0 and say nothing.
fn succeeds(noos: &mut Noos, args: &[&str]) {
    let output = noos
        .reset_args()
        .args(args)
        .output()
        .expect("run the noos binary");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "`noos {}`: {output:?}",
        args.join(" ")
    );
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

/// `<NODE_ID>:<NAME>` for `name` on `inviter`.
fn on(inviter: &Inviter, name: &str) -> String {
    format!("{}:{name}", inviter.id())
}

/// Every byte read from standard input reaches a member's exposed TCP address, and every byte
/// read from it is written to standard output, unchanged and in order, as each arrives: bytes
/// that aren't text included, on every platform.
#[test]
fn bytes_pass_both_ways_unchanged() {
    let mut nodes = TwoNodes::start();
    let port = free_port();
    let _server = Server::echo(v4(port));
    nodes.inviter.node().expose_tcp("web", &tcp(port));

    let mut connect = Connect::start(&mut nodes.run, &on(&nodes.inviter, "web"));

    // Each answered before more is written, as a program that waits for its answer writes.
    connect.echoes(b"hello");
    connect.echoes(&every_byte());
    connect.echoes(b"\r\n\n\r\x1a\0 line\r\n");
    connect.echoes(&megabyte());

    // The echo server closes once it reads the end of standard input.
    connect.end_stdin();
    exits_0(&mut connect, b"");
}

/// The bytes arrive at the exposed socket exactly as written, and the socket's bytes arrive on
/// standard output exactly as it wrote them, each way on its own.
#[test]
fn the_exposed_end_sees_exactly_what_was_written() {
    let mut nodes = TwoNodes::start();
    let port = free_port();
    let server = Server::bind(v4(port));
    nodes.inviter.node().expose_tcp("web", &tcp(port));

    let mut connect = Connect::start(&mut nodes.run, &on(&nodes.inviter, "web"));
    let sent = every_byte();
    connect.write(&sent);
    let mut far = server.next();
    let mut arrived = vec![0; sent.len()];
    far.read_exact(&mut arrived)
        .expect("read what was written to standard input");
    assert_eq!(arrived, sent, "standard input arrived unchanged");

    let answer: Vec<u8> = every_byte().into_iter().rev().collect();
    far.write_all(&answer).expect("write from the exposed end");
    assert_eq!(
        connect.read(answer.len()),
        answer,
        "written to standard output"
    );

    drop(far);
    exits_0(&mut connect, b"");
}

/// When standard input ends, the exposed socket reads its end, and what the socket sends after
/// that is still written to standard output; `noos connect` exits 0 once the socket's side has
/// closed and all of it is written.
#[test]
fn after_stdin_ends_what_the_socket_sends_is_still_written() {
    let mut nodes = TwoNodes::start();
    let port = free_port();
    let server = Server::bind(v4(port));
    nodes.inviter.node().expose_tcp("web", &tcp(port));

    let mut connect = Connect::start(&mut nodes.run, &on(&nodes.inviter, "web"));
    connect.write(b"the question");
    connect.end_stdin();

    // The socket's side sees standard input's bytes and then its end, and only then answers.
    let mut far = server.next();
    assert_eq!(read_to_close(&mut far), b"the question");
    let answer = megabyte();
    far.write_all(&answer)
        .expect("answer after standard input ended");
    drop(far);

    exits_0(&mut connect, &answer);
}

/// When the socket's side closes first, `noos connect` writes everything it sent and exits 0,
/// with its standard input still open.
#[test]
fn when_the_socket_closes_first_everything_it_sent_is_written() {
    let mut nodes = TwoNodes::start();
    let port = free_port();
    let server = Server::bind(v4(port));
    nodes.inviter.node().expose_tcp("web", &tcp(port));

    let mut connect = Connect::start(&mut nodes.run, &on(&nodes.inviter, "web"));
    connect.write(b"hi");
    let mut far = server.next();
    let mut arrived = [0; 2];
    far.read_exact(&mut arrived).expect("read standard input");
    assert_eq!(&arrived, b"hi");

    let goodbye = megabyte();
    far.write_all(&goodbye).expect("write from the exposed end");
    drop(far);

    // Standard input is still open: `finish` doesn't end it.
    exits_0(&mut connect, &goodbye);
}

/// Close `stream` by resetting it, as a program that closes with bytes unread does, and as
/// Windows may close a connection: with `SO_LINGER` at 0, the close is a reset, not an end.
fn reset(stream: std::net::TcpStream) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .expect("a runtime to reset the connection in");
    let _entered = runtime.enter();
    stream.set_nonblocking(true).expect("a nonblocking stream");
    let stream = tokio::net::TcpStream::from_std(stream).expect("the stream, in tokio");
    stream.set_zero_linger().expect("SO_LINGER 0");
    drop(stream);
}

/// A member's socket whose side resets the connection, rather than ending it, has closed all the
/// same: `noos connect` exits 0, with its standard input still open.
#[test]
fn when_a_members_socket_resets_the_connection_it_exits_0() {
    let mut nodes = TwoNodes::start();
    let port = free_port();
    let server = Server::bind(v4(port));
    nodes.inviter.node().expose_tcp("web", &tcp(port));

    let mut connect = Connect::start(&mut nodes.run, &on(&nodes.inviter, "web"));
    connect.write(b"hi");
    let mut far = server.next();
    let mut arrived = [0; 2];
    far.read_exact(&mut arrived).expect("read standard input");
    reset(far);

    exits_0(&mut connect, b"");
}

/// The same for this node's own socket.
#[test]
fn when_this_nodes_own_socket_resets_the_connection_it_exits_0() {
    let port = free_port();
    let server = Server::bind(v4(port));
    let mut run = Noos::new();
    succeeds(&mut run, &["expose", "web", &tcp(port)]);

    let mut connect = Connect::start(&mut run, "web");
    connect.write(b"hi");
    let mut far = server.next();
    let mut arrived = [0; 2];
    far.read_exact(&mut arrived).expect("read standard input");
    reset(far);

    exits_0(&mut connect, b"");
}

/// The first connection to `listener` within [`WAIT`].
#[cfg(unix)]
fn accept_one(listener: &std::os::unix::net::UnixListener) -> std::os::unix::net::UnixStream {
    listener
        .set_nonblocking(true)
        .expect("a listener that can time out");
    let deadline = Instant::now() + WAIT;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).expect("a blocking stream");
                return stream;
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "a connection within {WAIT:?}");
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => panic!("accept: {err}"),
        }
    }
}

/// Expect the other end of `far` to close within [`WAIT`], without writing to it: a write would
/// be read by the other end, and could be what closes it.
///
/// A Unix socket tells the two apart: after the other end's end of writing, `far` reads its end,
/// and only once the other end has closed is `far`'s writing closed too. A TCP connection whose
/// other end has ended its writing says nothing more when it closes.
#[cfg(unix)]
fn other_end_closes(far: std::os::unix::net::UnixStream) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime to watch the connection in");
    runtime.block_on(async {
        far.set_nonblocking(true).expect("a nonblocking stream");
        let far = tokio::net::UnixStream::from_std(far).expect("the stream, in tokio");
        let closed = async {
            loop {
                let ready = far
                    .ready(tokio::io::Interest::WRITABLE)
                    .await
                    .expect("the connection's readiness");
                if ready.is_write_closed() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(WAIT, closed)
            .await
            .expect("the exposed end's connection closed");
    });
}

/// Start `noos connect <target>` to the socket `listener` is, end its standard input, and once the
/// exposed end has read it and its end, kill it: the exposed end's connection must close, though
/// it never sent anything.
#[cfg(unix)]
fn killed_after_stdin_ends_closes(
    noos: &mut Noos,
    target: &str,
    listener: &std::os::unix::net::UnixListener,
) {
    let mut connect = Connect::start(noos, target);
    connect.write(b"hi");
    connect.end_stdin();
    let mut far = accept_one(listener);
    far.set_read_timeout(Some(WAIT)).expect("a read timeout");
    let mut arrived = Vec::new();
    far.read_to_end(&mut arrived)
        .expect("read standard input and its end");
    assert_eq!(arrived, b"hi", "standard input and its end");

    // Dropping it kills it.
    drop(connect);
    other_end_closes(far);
}

/// A `noos connect` that goes away after its standard input ended, as a proxy command ssh kills
/// does, closes its connection to a member's socket, though the socket sends nothing.
#[cfg(unix)]
#[test]
fn a_member_closes_the_socket_when_connect_goes_away_after_stdin_ends() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let exposed = sockets.path().join("web.sock");
    let listener = std::os::unix::net::UnixListener::bind(&exposed).expect("bind the socket");
    let mut nodes = TwoNodes::start();
    nodes.inviter.node().expose("web", &exposed);

    killed_after_stdin_ends_closes(&mut nodes.run, &on(&nodes.inviter, "web"), &listener);
}

/// The same for this node's own socket.
#[cfg(unix)]
#[test]
fn this_node_closes_its_socket_when_connect_goes_away_after_stdin_ends() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let exposed = sockets.path().join("web.sock");
    let listener = std::os::unix::net::UnixListener::bind(&exposed).expect("bind the socket");
    let mut run = Noos::new();
    let path = exposed.to_str().expect("a UTF-8 path");
    succeeds(&mut run, &["expose", "web", path]);

    killed_after_stdin_ends_closes(&mut run, "web", &listener);
}

/// A node connects to a socket it exposes itself, given its own ID, in no network.
#[test]
fn this_nodes_own_socket_is_connected_outside_a_network() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    let mut run = Noos::new();
    succeeds(&mut run, &["expose", "web", &tcp(port)]);
    let this = node_id(run.config());

    let mut connect = Connect::start(&mut run, &format!("{this}:web"));
    connect.echoes(b"to myself");
    connect.end_stdin();
    exits_0(&mut connect, b"");
}

/// `noos connect` starts this node when it isn't running, as `noos forward` does.
#[test]
fn connect_starts_the_node() {
    let port = free_port();
    let _server = Labelled::serve(port, "this node");
    let mut run = Noos::new();
    succeeds(&mut run, &["expose", "web", &tcp(port)]);
    let this = node_id(run.config());

    for target in [format!("{this}:web"), "web".to_owned()] {
        succeeds(&mut run, &["stop"]);
        assert!(!node_running(run.config()));

        let mut connect = Connect::start(&mut run, &target);
        assert_eq!(connect.line(), "this node", "`noos connect {target}`");
        connect.echoes(b"started");
        connect.end_stdin();
        exits_0(&mut connect, b"");
        assert!(
            node_running(run.config()),
            "`noos connect {target}` started the node"
        );
    }
}

/// Connect to `name` with no node ID, expect the server labelled `label` to answer, then end
/// standard input and expect exit 0.
fn reaches(noos: &mut Noos, name: &str, label: &str) {
    let mut connect = Connect::start(noos, name);
    assert_eq!(
        connect.line(),
        label,
        "`noos connect {name}` went to {label}"
    );
    connect.echoes(b"and back");
    connect.end_stdin();
    exits_0(&mut connect, b"");
}

/// With a name alone, a node in no network connects to a name it exposes itself.
#[test]
fn by_name_uses_this_node_outside_a_network() {
    let port = free_port();
    let _server = Labelled::serve(port, "this node");
    let mut run = Noos::new();
    succeeds(&mut run, &["expose", "web", &tcp(port)]);

    reaches(&mut run, "web", "this node");
}

/// With a name alone, the connection goes to this node when it exposes the name, rather than to
/// a member that does.
#[test]
fn by_name_uses_this_node_when_it_exposes_the_name() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let (ours, theirs) = (free_port(), free_port());
    let _ours = Labelled::serve(ours, "this node");
    let _theirs = Labelled::serve(theirs, "member");
    nodes.inviter.node().expose_tcp("web", &tcp(theirs));
    succeeds(&mut nodes.run, &["expose", "web", &tcp(ours)]);
    until_services(
        &mut nodes.run,
        &listing(&[("web", &[this, nodes.inviter.id()])]),
    );

    reaches(&mut nodes.run, "web", "this node");
}

/// With a name alone, when this node doesn't expose it, the connection goes to the first by node
/// ID of the members that do.
#[test]
fn by_name_uses_the_members_that_expose_it_by_node_id() {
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

    let expected = if nodes.inviter.id() < second.id() {
        "inviter"
    } else {
        "second"
    };
    reaches(&mut nodes.run, "web", expected);
}

/// With a name alone, a member that can't be reached is passed over for the next one that
/// exposes the name.
#[test]
fn by_name_tries_the_next_member_when_one_cannot_be_reached() {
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

    reaches(&mut run, "web", "second");
}

/// With a name alone, a member that doesn't accept the connection, because nothing listens where
/// it exposed the name, is passed over for the next one that exposes it.
#[test]
fn by_name_tries_the_next_member_when_one_does_not_accept() {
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

    reaches(&mut nodes.run, "web", "second");
}

/// With a name alone, when this node exposes it and doesn't accept the connection, a member that
/// exposes it is tried next.
#[test]
fn by_name_tries_the_members_when_this_node_does_not_accept() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let port = free_port();
    let _server = Labelled::serve(port, "member");
    nodes.inviter.node().expose_tcp("web", &tcp(port));
    // Nothing listens at this node's.
    succeeds(&mut nodes.run, &["expose", "web", &tcp(free_port())]);
    until_services(
        &mut nodes.run,
        &listing(&[("web", &[this, nodes.inviter.id()])]),
    );

    reaches(&mut nodes.run, "web", "member");
}

/// With a name alone that no node exposes, it says `noos: no node serves <NAME>`, writes nothing,
/// and exits 1: in a network, and in none.
#[test]
fn a_name_no_node_exposes_is_reported() {
    let mut nodes = TwoNodes::start();
    fails_with(&mut nodes.run, "web", "noos: no node serves web\n");

    let mut alone = Noos::new();
    fails_with(&mut alone, "web", "noos: no node serves web\n");
}

/// With a name alone that none of the nodes that expose it accepts, it fails the same way.
#[test]
fn a_name_no_node_accepts_is_reported() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    nodes.inviter.node().expose_tcp("web", &tcp(free_port()));
    succeeds(&mut nodes.run, &["expose", "web", &tcp(free_port())]);
    until_services(
        &mut nodes.run,
        &listing(&[("web", &[this, nodes.inviter.id()])]),
    );

    fails_with(&mut nodes.run, "web", "noos: no node serves web\n");
}

/// A node in no network can't connect to another node's socket.
#[test]
fn another_nodes_socket_in_no_network_is_refused() {
    let mut run = Noos::new();
    fails_with(
        &mut run,
        &format!("{STRANGER_HEX}:web"),
        "noos: this node is not in a network\n",
    );
}

/// A node can't connect to the socket of a node that isn't a member.
#[test]
fn a_node_that_is_not_a_member_is_refused() {
    let mut nodes = TwoNodes::start();
    fails_with(
        &mut nodes.run,
        &format!("{STRANGER_HEX}:web"),
        &format!("noos: {STRANGER_HEX} is not a member of this network\n"),
    );
}

/// A member whose node is gone can't be reached.
#[test]
fn a_member_that_cannot_be_reached_is_reported() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    let inviter = Inviter::spawn();
    inviter.node().expose_tcp("web", &tcp(port));
    let member = inviter.id();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    // A node of the test's own, so it gives up on a member sooner than a person's would.
    let node = LocalNode::in_dir_with(&home, |config| {
        config.ping_limit = Duration::from_secs(2);
    });
    node.join(&inviter);
    let mut run = Noos::in_dir(&home);
    let target = format!("{member}:web");
    let mut connect = Connect::start(&mut run, &target);
    connect.echoes(b"while it is there");
    connect.end_stdin();
    exits_0(&mut connect, b"");

    drop(inviter);

    fails_with(
        &mut run,
        &target,
        &format!("noos: could not reach {member}\n"),
    );
}

/// A name the member doesn't expose is reported as such.
#[test]
fn a_name_the_member_does_not_expose_is_reported() {
    let mut nodes = TwoNodes::start();
    nodes.inviter.node().expose_tcp("web", &tcp(free_port()));
    let member = nodes.inviter.id();

    fails_with(
        &mut nodes.run,
        &on(&nodes.inviter, "db"),
        &format!("noos: {member} does not expose db\n"),
    );
}

/// A member on a release from before `noos forward` doesn't expose anything.
#[test]
fn a_member_on_an_older_release_does_not_expose_anything() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    // A node that doesn't speak the protocol, as noos 0.1.12 doesn't, though it has the name.
    let inviter = Inviter::spawn_with(|config| config.share_sockets = false);
    inviter.node().expose_tcp("web", &tcp(port));
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);

    fails_with(
        &mut run,
        &format!("{}:web", inviter.id()),
        &format!("noos: {} does not expose web\n", inviter.id()),
    );
}

/// Nothing accepting connections at the address the member exposed is reported as the member not
/// connecting.
#[test]
fn nothing_at_the_exposed_address_is_reported() {
    let mut nodes = TwoNodes::start();
    nodes.inviter.node().expose_tcp("web", &tcp(free_port()));

    fails_with(
        &mut nodes.run,
        &on(&nodes.inviter, "web"),
        &format!("noos: {} could not connect to web\n", nodes.inviter.id()),
    );
}

/// A member that doesn't count this node as one of its members is reported as not a member.
#[test]
fn a_member_that_does_not_list_this_node_is_reported() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    let network = NetworkId::generate();
    let member_home = tempfile::tempdir().expect("the member's NOOS_HOME");
    seed_network_in(&member_home, network, &[]);
    let member = LocalNode::in_dir(&member_home);
    member.expose_tcp("web", &tcp(port));
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network_in(&home, network, &[member.addr()]);
    let _node = LocalNode::in_dir(&home);
    let mut run = Noos::in_dir(&home);

    fails_with(
        &mut run,
        &format!("{}:web", member.id()),
        &format!("noos: {} is not a member of this network\n", member.id()),
    );
}

/// A target that isn't a full node ID or a node's name, then `:`, then a valid name, or a valid
/// name alone, is a usage error, exit 2, before a node is started.
#[test]
fn a_target_that_is_not_a_node_id_and_a_name_is_a_usage_error() {
    // Uppercase, since 16 lowercase hex characters are a valid node name.
    let prefix = STRANGER_HEX[..16].to_uppercase();
    for target in [
        STRANGER_HEX.to_owned(),
        format!("{prefix}:web"),
        "forge-:web".to_owned(),
        format!("{STRANGER_HEX}:Web"),
        "Web".to_owned(),
    ] {
        let mut noos = Noos::new();
        let output = noos.args(["connect", &target]).output().expect("run noos");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{target}: {stderr}");
        assert!(stderr.starts_with("error: invalid value"), "{stderr}");
        assert!(output.stdout.is_empty());
        assert!(!node_running(noos.config()), "{target}: started no node");
    }
}

/// The same bytes both ways through a member's exposed Unix socket.
#[cfg(unix)]
#[test]
fn bytes_pass_both_ways_through_a_unix_socket() {
    let sockets = tempfile::tempdir().expect("a folder for sockets");
    let exposed = sockets.path().join("web.sock");
    let _server = crate::forward::Server::echo(&exposed);
    let mut nodes = TwoNodes::start();
    nodes.inviter.node().expose("web", &exposed);

    let mut connect = Connect::start(&mut nodes.run, &on(&nodes.inviter, "web"));
    connect.echoes(b"hello");
    connect.echoes(&every_byte());
    connect.echoes(&megabyte());
    connect.end_stdin();
    exits_0(&mut connect, b"");
}

/// The member's sshd: an SSH server of the test's own, in Rust, on a loopback port.
///
/// The gate's image has no OpenSSH, so russh, an SSH library, plays both sshd and ssh. It takes
/// one user key, and runs `echo <WORDS>` by sending `<WORDS>` back with exit status 0. Dropping it
/// stops it.
#[cfg(unix)]
struct Sshd {
    runtime: tokio::runtime::Runtime,
    port: u16,
}

/// The key the user logs in with, made from a fixed seed: the test needs one, not a secret one.
#[cfg(unix)]
fn user_key() -> russh::keys::PrivateKey {
    russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]).into()
}

#[cfg(unix)]
impl Sshd {
    fn start() -> Self {
        let runtime = tokio::runtime::Runtime::new().expect("a runtime for sshd");
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind(v4(0)))
            .expect("bind sshd");
        let port = listener.local_addr().expect("sshd's address").port();
        let config = std::sync::Arc::new(russh::server::Config {
            keys: vec![russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[1; 32]).into()],
            ..Default::default()
        });
        runtime.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let handler = SshdSession {
                    user_key: user_key().public_key().clone(),
                };
                if let Ok(session) =
                    russh::server::run_stream(config.clone(), stream, handler).await
                {
                    tokio::spawn(session);
                }
            }
        });
        Self { runtime, port }
    }
}

/// One connection to [`Sshd`].
#[cfg(unix)]
struct SshdSession {
    user_key: russh::keys::PublicKey,
}

#[cfg(unix)]
impl russh::server::Handler for SshdSession {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<russh::server::Auth, Self::Error> {
        Ok(if key.public_key.key_data() == self.user_key.key_data() {
            russh::server::Auth::Accept
        } else {
            russh::server::Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        _channel: russh::Channel<russh::server::Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: russh::ChannelId,
        data: &[u8],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        let Some(words) = data.strip_prefix(b"echo ") else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        session.channel_success(channel)?;
        session.data(channel, [words, b"\n"].concat())?;
        session.exit_status_request(channel, 0)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }
}

/// The ssh side: it trusts any host key, as `StrictHostKeyChecking=no` does.
#[cfg(unix)]
struct SshClient;

#[cfg(unix)]
impl russh::client::Handler for SshClient {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

/// What `ssh -o ProxyCommand='noos connect <NAME>' <USER>@<ANY_HOST> <COMMAND>` does with its
/// proxy command: run it with the shell, speak SSH over its standard input and output, log in
/// with the user's key and run the command. Returns what the command wrote and its exit status,
/// and the proxy command's exit code once ssh has disconnected.
#[cfg(unix)]
async fn ssh_through(
    proxy: &mut std::process::Command,
    user: &str,
    command: &str,
) -> (Vec<u8>, Option<u32>, Option<i32>) {
    let mut proxy =
        tokio::process::Command::from(std::mem::replace(proxy, std::process::Command::new("true")));
    let mut child = proxy
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("run the proxy command");
    let stream = tokio::io::join(
        child.stdout.take().expect("its stdout"),
        child.stdin.take().expect("its stdin"),
    );
    let config = std::sync::Arc::new(russh::client::Config::default());
    let mut ssh = russh::client::connect_stream(config, stream, SshClient)
        .await
        .expect("an SSH session through the proxy command");
    let key = russh::keys::PrivateKeyWithHashAlg::new(std::sync::Arc::new(user_key()), None);
    let auth = ssh
        .authenticate_publickey(user, key)
        .await
        .expect("authenticate");
    assert!(auth.success(), "the sshd took the user's key");

    let mut channel = ssh.channel_open_session().await.expect("open a session");
    channel.exec(true, command).await.expect("run the command");
    let mut output = Vec::new();
    let mut status = None;
    while let Some(message) = channel.wait().await {
        match message {
            russh::ChannelMsg::Data { data } => output.extend_from_slice(&data),
            russh::ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            _ => {}
        }
    }
    ssh.disconnect(russh::Disconnect::ByApplication, "", "en")
        .await
        .expect("disconnect");
    drop(ssh);
    let exit = child.wait().await.expect("the proxy command's exit");
    (output, status, exit.code())
}

/// `ssh -o ProxyCommand='noos connect <NAME>' <USER>@<ANY_HOST>` logs in to the sshd a member
/// exposes under `<NAME>`, and runs a command there. The proxy command is run as ssh runs it, by
/// name with the shell; an SSH client in Rust stands in for ssh (see [`Sshd`]).
#[cfg(unix)]
#[test]
fn ssh_logs_in_with_noos_connect_as_its_proxy_command() {
    let sshd = Sshd::start();
    let inviter = Inviter::spawn();
    inviter.node().expose_tcp("ssh", &tcp(sshd.port));
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);
    // By name alone, as the example in `noos connect --help` gives it: once this node has it.
    until_services(&mut run, &listing(&[("ssh", &[inviter.id()])]));

    // `noos` by name, as a person would write it: the one cargo built, first on PATH.
    let noos_dir = std::path::Path::new(env!("CARGO_BIN_EXE_noos"))
        .parent()
        .expect("noos's folder")
        .to_owned();
    let path = std::env::join_paths(std::iter::once(noos_dir).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .expect("a PATH");
    // As ssh runs a proxy command: `exec` it with the shell.
    let mut proxy = std::process::Command::new("sh");
    // This node's NOOS_HOME and network, which the proxy command inherits.
    for (key, value) in run.std_command().get_envs() {
        if let Some(value) = value {
            proxy.env(key, value);
        }
    }
    proxy
        .env("PATH", path)
        .args(["-c", "exec noos connect ssh"])
        .stderr(Stdio::null());

    let (output, status, proxy_exit) = sshd
        .runtime
        .block_on(async {
            tokio::time::timeout(
                EXIT_WAIT,
                ssh_through(&mut proxy, "user", "echo logged-in-through-noos"),
            )
            .await
        })
        .expect("ssh to finish in time");
    let output = String::from_utf8_lossy(&output);
    assert_eq!(
        output, "logged-in-through-noos\n",
        "the command ran on the sshd's side"
    );
    assert_eq!(status, Some(0), "the command's exit status");
    assert_eq!(proxy_exit, Some(0), "noos connect exits 0 once ssh is done");
}
