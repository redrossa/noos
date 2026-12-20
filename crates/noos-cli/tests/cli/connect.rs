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
use crate::services::{
    Labelled, Member, listing, reach, services, tcp, until_member, until_services,
};
use crate::tcp::{Server, free_port, read_to_close, v4};

const WAIT: Duration = Duration::from_secs(10);

const EXIT_WAIT: Duration = Duration::from_secs(30);

fn megabyte() -> Vec<u8> {
    (0..1 << 20).map(|i: u32| (i % 251) as u8).collect()
}

fn every_byte() -> Vec<u8> {
    (0..=255).collect()
}

struct Connect {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
}

#[derive(Debug)]
struct Finished {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

impl Connect {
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

    fn write(&mut self, bytes: &[u8]) {
        self.stdin
            .as_mut()
            .expect("standard input not ended yet")
            .write_all(bytes)
            .expect("write to `noos connect`'s standard input");
    }

    fn end_stdin(&mut self) {
        self.stdin = None;
    }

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

    fn read(&mut self, len: usize) -> Vec<u8> {
        self.fill(len);
        self.pending.drain(..len).collect()
    }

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

    fn echoes(&mut self, bytes: &[u8]) {
        self.write(bytes);
        assert!(
            self.read(bytes.len()) == bytes,
            "the bytes came back unchanged"
        );
    }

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
            .map_or_default(|thread| thread.join().expect("read stderr"));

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

fn on(inviter: &Inviter, name: &str) -> String {
    format!("{}:{name}", inviter.id())
}

#[test]
fn bytes_pass_both_ways_unchanged() {
    let mut nodes = TwoNodes::start();
    let port = free_port();
    let _server = Server::echo(v4(port));
    nodes.inviter.node().expose_tcp("web", &tcp(port));

    let mut connect = Connect::start(&mut nodes.run, &on(&nodes.inviter, "web"));

    connect.echoes(b"hello");
    connect.echoes(&every_byte());
    connect.echoes(b"\r\n\n\r\x1a\0 line\r\n");
    connect.echoes(&megabyte());

    connect.end_stdin();
    exits_0(&mut connect, b"");
}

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

#[test]
fn after_stdin_ends_what_the_socket_sends_is_still_written() {
    let mut nodes = TwoNodes::start();
    let port = free_port();
    let server = Server::bind(v4(port));
    nodes.inviter.node().expose_tcp("web", &tcp(port));

    let mut connect = Connect::start(&mut nodes.run, &on(&nodes.inviter, "web"));
    connect.write(b"the question");
    connect.end_stdin();

    let mut far = server.next();
    assert_eq!(read_to_close(&mut far), b"the question");
    let answer = megabyte();
    far.write_all(&answer)
        .expect("answer after standard input ended");
    drop(far);

    exits_0(&mut connect, &answer);
}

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

    exits_0(&mut connect, &goodbye);
}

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

    drop(connect);
    other_end_closes(far);
}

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

#[test]
fn by_name_uses_this_node_outside_a_network() {
    let port = free_port();
    let _server = Labelled::serve(port, "this node");
    let mut run = Noos::new();
    succeeds(&mut run, &["expose", "web", &tcp(port)]);

    reaches(&mut run, "web", "this node");
}

#[test]
fn by_name_uses_the_node_that_exposed_the_name_last() {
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
    succeeds(&mut nodes.run, &["expose", "web", &tcp(ours)]);
    until_services(&mut nodes.run, &listing(&[("web", Some(ours), &[this])]));

    reaches(&mut nodes.run, "web", "this node");

    nodes.inviter.node().expose_tcp("web", &tcp(theirs));
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(theirs), &[nodes.inviter.id()])]),
    );

    reaches(&mut nodes.run, "web", "member");
}

#[test]
fn by_name_reports_the_node_that_exposes_it_when_it_cannot_be_reached() {
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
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

    drop(member);
    assert_eq!(services(&mut run), listing(&[("web", Some(port), &[gone])]));

    fails_with(&mut run, "web", "noos: no node serves web\n");
}

#[test]
fn a_name_no_node_exposes_is_reported() {
    let mut nodes = TwoNodes::start();
    fails_with(&mut nodes.run, "web", "noos: no node serves web\n");

    let mut alone = Noos::new();
    fails_with(&mut alone, "web", "noos: no node serves web\n");
}

#[test]
fn by_name_tries_each_previous_release_member_in_turn() {
    let mut nodes = TwoNodes::start();
    let old = |inviter: &Inviter| {
        Member::join_with(inviter, |config| {
            config.withhold(noos_node::Shared::ExposureTimes);
        })
    };
    reach(&mut nodes.run, nodes.inviter.id());
    let mut members = [old(&nodes.inviter), old(&nodes.inviter)];
    members.sort_by_key(Member::id);
    for member in &members {
        until_member(&nodes.run, member.id());
    }
    let port = free_port();
    let _server = Labelled::serve(port, "second");
    members[0].node.expose_tcp("web", &tcp(free_port()));
    members[1].node.expose_tcp("web", &tcp(port));
    until_services(
        &mut nodes.run,
        &listing(&[("web", None, &[members[0].id(), members[1].id()])]),
    );

    reaches(&mut nodes.run, "web", "second");
}

#[test]
fn a_name_no_node_accepts_is_reported() {
    let mut nodes = TwoNodes::start();
    let this = nodes.this();
    let (theirs, ours) = (free_port(), free_port());
    nodes.inviter.node().expose_tcp("web", &tcp(theirs));
    until_services(
        &mut nodes.run,
        &listing(&[("web", Some(theirs), &[nodes.inviter.id()])]),
    );
    succeeds(&mut nodes.run, &["expose", "web", &tcp(ours)]);
    until_services(&mut nodes.run, &listing(&[("web", Some(ours), &[this])]));

    fails_with(&mut nodes.run, "web", "noos: no node serves web\n");
}

#[test]
fn another_nodes_socket_in_no_network_is_refused() {
    let mut run = Noos::new();
    fails_with(
        &mut run,
        &format!("{STRANGER_HEX}:web"),
        "noos: this node is not in a network\n",
    );
}

#[test]
fn a_node_that_is_not_a_member_is_refused() {
    let mut nodes = TwoNodes::start();
    fails_with(
        &mut nodes.run,
        &format!("{STRANGER_HEX}:web"),
        &format!("noos: {STRANGER_HEX} is not a member of this network\n"),
    );
}

#[test]
fn a_member_that_cannot_be_reached_is_reported() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    let inviter = Inviter::spawn();
    inviter.node().expose_tcp("web", &tcp(port));
    let member = inviter.id();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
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

#[test]
fn a_member_on_an_older_release_does_not_expose_anything() {
    let port = free_port();
    let _server = Server::echo(v4(port));
    let inviter = Inviter::spawn_with(|config| config.withhold(noos_node::Shared::Sockets));
    inviter.node().expose_tcp("web", &tcp(port));
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);

    fails_with(
        &mut run,
        &format!("{}:web", inviter.id()),
        &format!("noos: {} does not expose web\n", inviter.id()),
    );
}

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

#[test]
fn a_target_that_is_not_a_node_id_and_a_name_is_a_usage_error() {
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
        assert_eq!(output.stdout, b"");
        assert!(!node_running(noos.config()), "{target}: started no node");
    }
}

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

#[cfg(unix)]
struct Sshd {
    runtime: tokio::runtime::Runtime,
    port: u16,
}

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

#[cfg(unix)]
struct SshdSession {
    user_key: russh::keys::PublicKey,
}

#[cfg(unix)]
impl russh::server::Handler for SshdSession {
    type Error = russh::Error;

    fn auth_publickey(
        &mut self,
        _user: &str,
        key: russh::server::VerifiedPublicKey<'_>,
    ) -> impl Future<Output = Result<russh::server::Auth, Self::Error>> + Send {
        std::future::ready(Ok(
            if key.public_key.key_data() == self.user_key.key_data() {
                russh::server::Auth::Accept
            } else {
                russh::server::Auth::reject()
            },
        ))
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

    fn exec_request(
        &mut self,
        channel: russh::ChannelId,
        data: &[u8],
        session: &mut russh::server::Session,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(echo(channel, data, session))
    }
}

#[cfg(unix)]
fn echo(
    channel: russh::ChannelId,
    data: &[u8],
    session: &mut russh::server::Session,
) -> Result<(), russh::Error> {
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

#[cfg(unix)]
struct SshClient;

#[cfg(unix)]
impl russh::client::Handler for SshClient {
    type Error = russh::Error;

    fn check_server_key(
        &mut self,
        _key: &russh::keys::PublicKeyOrCertificate,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(true))
    }
}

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

#[cfg(unix)]
#[test]
fn ssh_logs_in_with_noos_connect_as_its_proxy_command() {
    let sshd = Sshd::start();
    let inviter = Inviter::spawn();
    inviter.node().expose_tcp("ssh", &tcp(sshd.port));
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);
    until_services(
        &mut run,
        &listing(&[("ssh", Some(sshd.port), &[inviter.id()])]),
    );

    let noos_dir = std::path::Path::new(env!("CARGO_BIN_EXE_noos"))
        .parent()
        .expect("noos's folder")
        .to_owned();
    let path = std::env::join_paths(std::iter::once(noos_dir).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .expect("a PATH");
    let mut proxy = std::process::Command::new("sh");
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
