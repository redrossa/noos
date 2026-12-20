//! `noos forward`: a member's exposed Unix socket, served at a local path.
//!
//! Each test puts a socket server of its own behind a name a node exposes, runs `noos forward`
//! against that name, and connects to the path it serves, the way a program on this machine
//! would. The member is a node inside the test ([`Inviter`], [`LocalNode`]), or this node itself.

use std::{
    io::{Read, Write},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use noos_node::{NetworkId, NodeId};
use tempfile::TempDir;

use crate::common::{
    Inviter, LocalNode, Noos, Running, STRANGER_HEX, joined_node, node_id, seed_network_in,
    wait_until,
};

/// How long a test waits for a server to be connected to, or for bytes to arrive.
const WAIT: Duration = Duration::from_secs(10);

/// A Unix socket server of the test's own, at a path a node exposes.
///
/// It either echoes every connection back, or hands each one to the test, which is how a test
/// sees what arrived at the exposed end. Dropping it stops it.
pub(crate) struct Server {
    accepted: mpsc::Receiver<UnixStream>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    /// A server at `path` that hands each connection to [`Server::next`].
    fn bind(path: &Path) -> Self {
        Self::serve(path, false)
    }

    /// A server at `path` that writes back whatever each connection sends it, until that
    /// connection closes.
    pub(crate) fn echo(path: &Path) -> Self {
        Self::serve(path, true)
    }

    fn serve(path: &Path, echo: bool) -> Self {
        let listener =
            UnixListener::bind(path).unwrap_or_else(|err| panic!("bind {}: {err}", path.display()));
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
    fn next(&self) -> UnixStream {
        let stream = self
            .accepted
            .recv_timeout(WAIT)
            .expect("a connection to the exposed socket");
        // macOS refuses a timeout on a socket whose other end has already closed, which is a
        // socket a read won't wait on anyway.
        let _ = stream.set_read_timeout(Some(WAIT));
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

/// Run `noos forward <node>:<name> <path>` and wait until it serves `path`.
fn forward(run: &mut Noos, node: NodeId, name: &str, path: &Path) -> Running {
    let running = run
        .reset_args()
        .args(["forward", &format!("{node}:{name}")])
        .arg(path)
        .spawn();
    wait_until("`noos forward` to serve its socket", || is_socket(path));
    running
}

fn is_socket(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

/// Connect to `path`, the way a program on this machine would.
fn connect(path: &Path) -> UnixStream {
    let stream = UnixStream::connect(path)
        .unwrap_or_else(|err| panic!("connect to {}: {err}", path.display()));
    // A connection the forward refuses may already be closed, which macOS won't set a timeout on.
    let _ = stream.set_read_timeout(Some(WAIT));
    stream
}

/// Send `bytes` on `stream` and read the same bytes back, as an echo server answers them.
fn echoes(stream: &mut UnixStream, bytes: &[u8]) {
    stream.write_all(bytes).expect("write to the forward");
    let mut back = vec![0; bytes.len()];
    stream
        .read_exact(&mut back)
        .expect("read the echo back through the forward");
    assert_eq!(back, bytes, "the bytes came back unchanged");
}

/// Everything `stream` has to read until it is closed, which must come within [`WAIT`].
///
/// A connection closed with bytes this end wrote still unread reads as reset rather than ended,
/// which is a close all the same.
fn read_to_close(stream: &mut UnixStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return bytes,
            Ok(read) => bytes.extend_from_slice(&chunk[..read]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => (),
            Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => return bytes,
            Err(err) => panic!("the connection is closed, not left hanging: {err}"),
        }
    }
}

/// Stop a running `noos forward` with `signal`, and expect it to exit 0 having printed nothing.
fn stop(mut running: Running, signal: &str) {
    running.signal(signal);
    let status = running.wait();
    assert!(status.success(), "`noos forward` exited with {status}");
    assert_eq!(running.stdout_text(), "", "printed nothing");
    assert_eq!(running.stderr_text(), "", "said nothing");
}

/// A folder for the sockets of one test, short enough for a socket path.
fn sockets() -> TempDir {
    tempfile::tempdir().expect("a folder for sockets")
}

/// A `noos` node in a network with `inviter`, which exposes an echo server as `web`.
///
/// Its fields go in the order they stop: this node before its `NOOS_HOME`, and the sockets last.
struct TwoNodes {
    run: Noos,
    _home: TempDir,
    inviter: Inviter,
    _server: Server,
    sockets: TempDir,
}

impl TwoNodes {
    fn start() -> Self {
        let sockets = sockets();
        let server = Server::echo(&sockets.path().join("web.sock"));
        let inviter = Inviter::spawn();
        inviter
            .node()
            .expose("web", &sockets.path().join("web.sock"));
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let run = joined_node(&home, &inviter);

        Self {
            run,
            _home: home,
            inviter,
            _server: server,
            sockets,
        }
    }

    /// Where `noos forward` serves the member's socket.
    fn local(&self) -> PathBuf {
        self.sockets.path().join("local.sock")
    }
}

/// Bytes written on either end arrive at the other end, in order and unchanged, and `noos forward`
/// prints nothing while it works, and exits 0 on SIGTERM.
#[test]
fn bytes_pass_both_ways_unchanged() {
    let mut nodes = TwoNodes::start();
    let local = nodes.local();
    let running = forward(&mut nodes.run, nodes.inviter.id(), "web", &local);

    let mut stream = connect(&local);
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

    drop(stream);
    stop(running, "TERM");
}

/// When the local end closes, the exposed end is closed once the bytes already written have
/// arrived.
#[test]
fn closing_the_local_end_closes_the_exposed_end_after_its_bytes() {
    let sockets = sockets();
    let exposed = sockets.path().join("web.sock");
    let server = Server::bind(&exposed);
    let inviter = Inviter::spawn();
    inviter.node().expose("web", &exposed);
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);
    let local = sockets.path().join("local.sock");
    let running = forward(&mut run, inviter.id(), "web", &local);

    let mut stream = connect(&local);
    stream.write_all(b"goodbye").expect("write to the forward");
    drop(stream);

    let mut far = server.next();
    assert_eq!(read_to_close(&mut far), b"goodbye");

    stop(running, "TERM");
}

/// When the exposed end closes, the local end is closed once the bytes already written have
/// arrived.
#[test]
fn closing_the_exposed_end_closes_the_local_end_after_its_bytes() {
    let sockets = sockets();
    let exposed = sockets.path().join("web.sock");
    let server = Server::bind(&exposed);
    let inviter = Inviter::spawn();
    inviter.node().expose("web", &exposed);
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);
    let local = sockets.path().join("local.sock");
    let running = forward(&mut run, inviter.id(), "web", &local);

    let mut stream = connect(&local);
    let mut far = server.next();
    far.write_all(b"goodbye")
        .expect("write from the exposed end");
    drop(far);

    assert_eq!(read_to_close(&mut stream), b"goodbye");

    stop(running, "TERM");
}

/// The socket `noos forward` serves has mode `0600`.
#[test]
fn the_socket_is_private_to_its_user() {
    let mut nodes = TwoNodes::start();
    let local = nodes.local();
    let running = forward(&mut nodes.run, nodes.inviter.id(), "web", &local);

    let mode = std::fs::metadata(&local)
        .expect("the socket is there")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "mode {mode:o}");

    stop(running, "TERM");
}

/// A node forwards a socket it exposes itself, in no network.
#[test]
fn this_nodes_own_socket_is_forwarded_outside_a_network() {
    let sockets = sockets();
    let exposed = sockets.path().join("web.sock");
    let _server = Server::echo(&exposed);
    let mut run = Noos::new();
    run.args(["expose", "web"]).arg(&exposed).assert().success();
    let this = node_id(run.config());
    let local = sockets.path().join("local.sock");

    let running = forward(&mut run, this, "web", &local);

    echoes(&mut connect(&local), b"to myself");
    stop(running, "TERM");
}

/// A node forwards a socket it exposes itself in a network too, where it is not its own member.
#[test]
fn this_nodes_own_socket_is_forwarded_in_a_network() {
    let mut nodes = TwoNodes::start();
    let exposed = nodes.sockets.path().join("own.sock");
    let _server = Server::echo(&exposed);
    nodes
        .run
        .reset_args()
        .args(["expose", "own"])
        .arg(&exposed)
        .assert()
        .success();
    let this = node_id(nodes.run.config());
    let local = nodes.local();

    let running = forward(&mut nodes.run, this, "own", &local);

    echoes(&mut connect(&local), b"to myself");
    stop(running, "TERM");
}

/// Several connections work at once, each on its own: closing one doesn't affect the others, nor
/// does one that fails.
#[test]
fn connections_are_independent() {
    let mut nodes = TwoNodes::start();
    let local = nodes.local();
    let mut running = forward(&mut nodes.run, nodes.inviter.id(), "web", &local);

    let mut first = connect(&local);
    let mut second = connect(&local);
    let mut third = connect(&local);
    echoes(&mut first, b"one");
    echoes(&mut second, b"two");
    echoes(&mut third, b"three");

    drop(first);
    echoes(&mut second, b"two again");
    echoes(&mut third, b"three again");

    // One that fails: the member stops exposing the name for a moment.
    nodes.inviter.node().unexpose("web");
    let mut failing = connect(&local);
    assert_eq!(read_to_close(&mut failing), b"");
    assert_eq!(
        running.stderr_line(),
        format!("noos: {} does not expose web", nodes.inviter.id())
    );
    echoes(&mut second, b"two still");
    echoes(&mut third, b"three still");

    let exposed = nodes.sockets.path().join("web.sock");
    nodes.inviter.node().expose("web", &exposed);
    echoes(&mut connect(&local), b"four");

    drop((second, third));
    stop(running, "TERM");
}

/// On Ctrl+C or SIGTERM, `noos forward` closes its open connections, removes its socket, and exits
/// 0.
#[test]
fn a_signal_closes_the_connections_and_removes_the_socket() {
    for signal in ["INT", "TERM"] {
        let mut nodes = TwoNodes::start();
        let local = nodes.local();
        let running = forward(&mut nodes.run, nodes.inviter.id(), "web", &local);
        let mut stream = connect(&local);
        echoes(&mut stream, b"before");

        stop(running, signal);

        assert!(
            std::fs::symlink_metadata(&local).is_err(),
            "SIG{signal} removed the socket"
        );
        assert_eq!(
            read_to_close(&mut stream),
            b"",
            "SIG{signal} closed the open connection"
        );
    }
}

/// Run `noos <args>` and expect exit 1, nothing printed, and exactly `error` said.
fn fails_with(run: &mut Noos, args: &[&str], path: &Path, error: &str) {
    let output = run
        .reset_args()
        .args(args)
        .arg(path)
        .output()
        .expect("run noos");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "`noos {args:?}`: {stderr}");
    assert_eq!(stderr, error);
    assert_eq!(output.stdout, b"");
}

/// Something already at the path is refused before anything is created, and left as it was. A
/// relative path is named absolute.
#[test]
fn a_path_that_exists_is_refused() {
    let sockets = sockets();
    let cwd = sockets.path().canonicalize().expect("the folder's path");
    std::fs::write(cwd.join("taken"), b"mine").expect("write a file");
    let mut run = Noos::new();
    run.current_dir(&cwd);
    run.reset_args().arg("exposed").assert().success();
    let this = node_id(run.config());
    let target = format!("{this}:web");

    fails_with(
        &mut run,
        &["forward", &target],
        Path::new("taken"),
        &format!("noos: {} already exists\n", cwd.join("taken").display()),
    );

    assert_eq!(std::fs::read(cwd.join("taken")).expect("the file"), b"mine");
}

/// A node in no network refuses to forward another node's socket, and creates nothing.
#[test]
fn forwarding_in_no_network_is_refused() {
    let sockets = sockets();
    let local = sockets.path().join("local.sock");
    let mut run = Noos::new();
    let target = format!("{STRANGER_HEX}:web");

    fails_with(
        &mut run,
        &["forward", &target],
        &local,
        "noos: this node is not in a network\n",
    );

    assert!(
        std::fs::symlink_metadata(&local).is_err(),
        "created nothing"
    );
}

/// A node refuses to forward the socket of a node that is not a member, and creates nothing.
#[test]
fn forwarding_from_a_node_that_is_not_a_member_is_refused() {
    let mut nodes = TwoNodes::start();
    let local = nodes.local();
    let target = format!("{STRANGER_HEX}:web");

    fails_with(
        &mut nodes.run,
        &["forward", &target],
        &local,
        &format!("noos: {STRANGER_HEX} is not a member of this network\n"),
    );

    assert!(
        std::fs::symlink_metadata(&local).is_err(),
        "created nothing"
    );
}

/// The path is checked first: a path that exists is what a node in no network reports.
#[test]
fn an_existing_path_is_reported_before_a_missing_network() {
    let sockets = sockets();
    let taken = sockets.path().join("taken");
    std::fs::write(&taken, b"mine").expect("write a file");
    let mut run = Noos::new();
    let target = format!("{STRANGER_HEX}:web");

    fails_with(
        &mut run,
        &["forward", &target],
        &taken,
        &format!("noos: {} already exists\n", taken.display()),
    );
}

/// A target that isn't a full node ID or a node's name, then `:`, then a valid name is a usage
/// error, exit 2.
#[test]
fn a_target_that_is_not_a_node_id_and_a_name_is_a_usage_error() {
    let sockets = sockets();
    let local = sockets.path().join("local.sock");
    let prefix = STRANGER_HEX[..16].to_uppercase();

    for target in [
        STRANGER_HEX.to_owned(),
        format!("{prefix}:web"),
        "forge-:web".to_owned(),
        format!("{STRANGER_HEX}:Web"),
    ] {
        let output = Noos::new()
            .args(["forward", &target])
            .arg(&local)
            .output()
            .expect("run noos");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{target}: {stderr}");
        assert!(stderr.starts_with("error: invalid value"), "{stderr}");
        assert!(
            std::fs::symlink_metadata(&local).is_err(),
            "created nothing"
        );
    }
}

/// A connection that can't be joined is closed without any bytes, `noos forward` says why in one
/// line, and keeps running.
fn refused(running: &mut Running, local: &Path, error: &str) {
    let mut stream = connect(local);
    assert_eq!(read_to_close(&mut stream), b"", "closed without any bytes");
    assert_eq!(running.stderr_line(), error);
    assert!(running.try_wait().is_none(), "`noos forward` keeps running");
}

/// A member whose node is gone can't be reached.
#[test]
fn a_member_that_cannot_be_reached_is_reported() {
    let sockets = sockets();
    let exposed = sockets.path().join("web.sock");
    let _server = Server::echo(&exposed);
    let inviter = Inviter::spawn();
    inviter.node().expose("web", &exposed);
    let member = inviter.id();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    // A node of the test's own, so it gives up on a member sooner than a person's would.
    let node = LocalNode::in_dir_with(&home, |config| {
        config.ping_limit = Duration::from_secs(2);
    });
    node.join(&inviter);
    let mut run = Noos::in_dir(&home);
    let local = sockets.path().join("local.sock");
    let mut running = forward(&mut run, member, "web", &local);
    echoes(&mut connect(&local), b"while it is there");

    drop(inviter);

    refused(
        &mut running,
        &local,
        &format!("noos: could not reach {member}"),
    );
    stop(running, "TERM");
}

/// A name the member doesn't expose is reported as such.
#[test]
fn a_name_the_member_does_not_expose_is_reported() {
    let mut nodes = TwoNodes::start();
    let local = nodes.local();
    let member = nodes.inviter.id();
    let mut running = forward(&mut nodes.run, member, "db", &local);

    refused(
        &mut running,
        &local,
        &format!("noos: {member} does not expose db"),
    );
    stop(running, "TERM");
}

/// A member on a release from before this feature doesn't expose anything.
#[test]
fn a_member_on_an_older_release_does_not_expose_anything() {
    let sockets = sockets();
    let exposed = sockets.path().join("web.sock");
    let _server = Server::echo(&exposed);
    // A node that doesn't speak the protocol, as noos 0.1.12 doesn't, though it has the name.
    let inviter = Inviter::spawn_with(|config| config.withhold(noos_node::Shared::Sockets));
    inviter.node().expose("web", &exposed);
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);
    let local = sockets.path().join("local.sock");
    let mut running = forward(&mut run, inviter.id(), "web", &local);

    refused(
        &mut running,
        &local,
        &format!("noos: {} does not expose web", inviter.id()),
    );
    stop(running, "TERM");
}

/// Nothing accepting connections at the path the member exposed is reported as the member not
/// connecting.
#[test]
fn nothing_at_the_exposed_path_is_reported() {
    let sockets = sockets();
    let inviter = Inviter::spawn();
    inviter
        .node()
        .expose("web", &sockets.path().join("nothing.sock"));
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);
    let local = sockets.path().join("local.sock");
    let mut running = forward(&mut run, inviter.id(), "web", &local);

    refused(
        &mut running,
        &local,
        &format!("noos: {} could not connect to web", inviter.id()),
    );
    stop(running, "TERM");
}

/// A member that doesn't count this node as one of its members is reported as not a member.
#[test]
fn a_member_that_does_not_list_this_node_is_reported() {
    let sockets = sockets();
    let exposed = sockets.path().join("web.sock");
    let _server = Server::echo(&exposed);
    let network = NetworkId::generate();
    let member_home = tempfile::tempdir().expect("the member's NOOS_HOME");
    seed_network_in(&member_home, network, &[]);
    let member = LocalNode::in_dir(&member_home);
    member.expose("web", &exposed);
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network_in(&home, network, &[member.addr()]);
    let _node = LocalNode::in_dir(&home);
    let mut run = Noos::in_dir(&home);
    let local = sockets.path().join("local.sock");
    let mut running = forward(&mut run, member.id(), "web", &local);

    refused(
        &mut running,
        &local,
        &format!("noos: {} is not a member of this network", member.id()),
    );
    stop(running, "TERM");
}

/// A frame asking a node to shut down, as `noos stop` sends it on the node's control socket.
const SHUTDOWN_FRAME: [u8; 5] = [0, 0, 0, 1, 1];

/// An exposed path that leads into the member's data folder through a symbolic link is not
/// connected to: the member's own control socket stays out of reach.
#[test]
fn a_path_that_leads_into_the_members_data_folder_is_not_connected() {
    let sockets = sockets();
    let link = sockets.path().join("link.sock");
    let inviter = Inviter::spawn();
    std::os::unix::fs::symlink(&inviter.config().socket_path, &link).expect("link");
    inviter.node().expose("web", &link);
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);
    let local = sockets.path().join("local.sock");
    let mut running = forward(&mut run, inviter.id(), "web", &local);

    let mut stream = connect(&local);
    let _ = stream.write_all(&SHUTDOWN_FRAME);
    assert_eq!(read_to_close(&mut stream), b"", "closed without any bytes");
    assert_eq!(
        running.stderr_line(),
        format!("noos: {} could not connect to web", inviter.id())
    );
    assert!(
        crate::common::node_running(inviter.config()),
        "the member's node is still answering its own commands"
    );

    stop(running, "TERM");
}

/// The same for a node's own socket.
#[test]
fn a_path_that_leads_into_this_nodes_data_folder_is_not_connected() {
    let sockets = sockets();
    let link = sockets.path().join("link");
    let mut run = Noos::new();
    run.arg("exposed").assert().success();
    std::os::unix::fs::symlink(&run.config().data_dir, &link).expect("link");
    run.reset_args()
        .args(["expose", "web"])
        .arg(link.join("noos.sock"))
        .assert()
        .success();
    let this = node_id(run.config());
    let local = sockets.path().join("local.sock");
    let mut running = forward(&mut run, this, "web", &local);

    let mut stream = connect(&local);
    let _ = stream.write_all(&SHUTDOWN_FRAME);
    assert_eq!(read_to_close(&mut stream), b"", "closed without any bytes");
    assert_eq!(
        running.stderr_line(),
        format!("noos: {this} could not connect to web")
    );
    assert!(
        crate::common::node_running(run.config()),
        "the node is still answering its own commands"
    );

    stop(running, "TERM");
}

/// Unexposing a name leaves the connections already open through it open; new ones are refused.
#[test]
fn a_connection_stays_open_after_its_name_is_unexposed() {
    let mut nodes = TwoNodes::start();
    let local = nodes.local();
    let member = nodes.inviter.id();
    let mut running = forward(&mut nodes.run, member, "web", &local);
    let mut stream = connect(&local);
    echoes(&mut stream, b"before");

    nodes.inviter.node().unexpose("web");

    echoes(&mut stream, b"after");
    refused(
        &mut running,
        &local,
        &format!("noos: {member} does not expose web"),
    );
    drop(stream);
    stop(running, "TERM");
}

/// When this node stops, the connections open through it close, and `noos forward` keeps running:
/// each connection made while no node runs is closed and reported, and one made once a node runs
/// again works.
#[test]
fn a_forward_whose_node_stops_keeps_running() {
    let sockets = sockets();
    let exposed = sockets.path().join("web.sock");
    let _server = Server::echo(&exposed);
    let mut run = Noos::new();
    run.args(["expose", "web"]).arg(&exposed).assert().success();
    let this = node_id(run.config());
    let local = sockets.path().join("local.sock");
    let mut running = forward(&mut run, this, "web", &local);
    let mut stream = connect(&local);
    echoes(&mut stream, b"before");

    run.reset_args().arg("stop").assert().success();

    assert_eq!(
        read_to_close(&mut stream),
        b"",
        "the open connection closed"
    );
    refused(&mut running, &local, "noos: the node is not running");

    run.reset_args().arg("start").assert().success();
    echoes(&mut connect(&local), b"again");

    stop(running, "TERM");
}

/// A signal sent the moment the socket appears is a stop like any other: exit 0, and the socket
/// removed. Tried several times, because what it guards against is a moment.
#[test]
fn a_signal_as_soon_as_the_socket_appears_still_removes_it() {
    let sockets = sockets();
    let exposed = sockets.path().join("web.sock");
    let _server = Server::echo(&exposed);
    let mut run = Noos::new();
    run.args(["expose", "web"]).arg(&exposed).assert().success();
    let this = node_id(run.config());
    let local = sockets.path().join("local.sock");

    for signal in ["TERM", "INT", "TERM", "INT", "TERM", "INT"] {
        let mut running = run
            .reset_args()
            .args(["forward", &format!("{this}:web")])
            .arg(&local)
            .spawn();
        // Polled as fast as it goes, so the signal follows the socket as closely as it can.
        let deadline = std::time::Instant::now() + WAIT;
        while !is_socket(&local) {
            assert!(
                std::time::Instant::now() < deadline,
                "`noos forward` served no socket"
            );
            std::thread::yield_now();
        }
        running.signal(signal);

        let status = running.wait();
        assert!(
            status.success(),
            "SIG{signal}: `noos forward` exited with {status}"
        );
        assert!(
            std::fs::symlink_metadata(&local).is_err(),
            "SIG{signal} removed the socket"
        );
    }
}
