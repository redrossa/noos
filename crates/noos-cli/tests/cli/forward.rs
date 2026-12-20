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

const WAIT: Duration = Duration::from_secs(10);

pub(crate) struct Server {
    accepted: mpsc::Receiver<UnixStream>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn bind(path: &Path) -> Self {
        Self::serve(path, false)
    }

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

    fn next(&self) -> UnixStream {
        let stream = self
            .accepted
            .recv_timeout(WAIT)
            .expect("a connection to the exposed socket");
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

fn connect(path: &Path) -> UnixStream {
    let stream = UnixStream::connect(path)
        .unwrap_or_else(|err| panic!("connect to {}: {err}", path.display()));
    let _ = stream.set_read_timeout(Some(WAIT));
    stream
}

fn echoes(stream: &mut UnixStream, bytes: &[u8]) {
    stream.write_all(bytes).expect("write to the forward");
    let mut back = vec![0; bytes.len()];
    stream
        .read_exact(&mut back)
        .expect("read the echo back through the forward");
    assert_eq!(back, bytes, "the bytes came back unchanged");
}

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

fn stop(mut running: Running, signal: &str) {
    running.signal(signal);
    let status = running.wait();
    assert!(status.success(), "`noos forward` exited with {status}");
    assert_eq!(running.stdout_text(), "", "printed nothing");
    assert_eq!(running.stderr_text(), "", "said nothing");
}

fn sockets() -> TempDir {
    tempfile::tempdir().expect("a folder for sockets")
}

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

    fn local(&self) -> PathBuf {
        self.sockets.path().join("local.sock")
    }
}

#[test]
fn bytes_pass_both_ways_unchanged() {
    let mut nodes = TwoNodes::start();
    let local = nodes.local();
    let running = forward(&mut nodes.run, nodes.inviter.id(), "web", &local);

    let mut stream = connect(&local);
    echoes(&mut stream, b"hello");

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

fn refused(running: &mut Running, local: &Path, error: &str) {
    let mut stream = connect(local);
    assert_eq!(read_to_close(&mut stream), b"", "closed without any bytes");
    assert_eq!(running.stderr_line(), error);
    assert!(running.try_wait().is_none(), "`noos forward` keeps running");
}

#[test]
fn a_member_that_cannot_be_reached_is_reported() {
    let sockets = sockets();
    let exposed = sockets.path().join("web.sock");
    let _server = Server::echo(&exposed);
    let inviter = Inviter::spawn();
    inviter.node().expose("web", &exposed);
    let member = inviter.id();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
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

#[test]
fn a_member_on_an_older_release_does_not_expose_anything() {
    let sockets = sockets();
    let exposed = sockets.path().join("web.sock");
    let _server = Server::echo(&exposed);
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

const SHUTDOWN_FRAME: [u8; 5] = [0, 0, 0, 1, 1];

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
