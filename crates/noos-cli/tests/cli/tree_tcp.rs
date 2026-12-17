//! The 9P file tree a node also serves on a loopback TCP address, `NOOS_9P_ADDRESS`, on every
//! platform: which addresses it takes, what a start that can't listen does, the token in
//! `9p-token` an attach must name, and that the tree is the one on `noos.9p`.
//!
//! A port is one [`free_port`] picked, as in `tcp.rs`, except a port in use, which is
//! [`taken_port`]'s. A client attaches with the token as its
//! attach name (`aname`), read from the node's data folder the way a program on this machine
//! would.

use std::{
    net::{SocketAddr, TcpListener, TcpStream},
    process::Output,
};

use noos_node::{Config, ENV_9P_ADDRESS};

use crate::{
    common::{Inviter, Noos, joined_node, node_id, node_running},
    ninep::{Client, EACCES, EBADF, ENOENT, Error, O_RDWR, O_WRONLY},
    tcp::{free_port, has_ipv6, v4, v6},
};

/// The names at the root, in the order a directory lists them.
const ROOT: [&str; 6] = ["network", "nodes", "resources", "run", "self", "version"];

/// What a command prints for a value of `NOOS_9P_ADDRESS` it doesn't take.
fn invalid(value: &str) -> String {
    format!(
        "noos: NOOS_9P_ADDRESS is '{value}'; it takes a loopback address such as 127.0.0.1:5640\n"
    )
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

/// Run `noos <args>`, whatever it does.
fn run(noos: &mut Noos, args: &[&str]) -> Output {
    noos.reset_args()
        .args(args)
        .output()
        .expect("run the noos binary")
}

/// Run `noos <args>`, which must exit within a minute, as a node that fails to start does rather
/// than run: its exit code, stdout and stderr.
fn run_to_exit(noos: &mut Noos, args: &[&str]) -> (Option<i32>, String, String) {
    let mut running = noos.reset_args().args(args).spawn();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        if let Some(status) = running.try_wait() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "`noos {}` is still running",
            args.join(" ")
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    (status.code(), running.stdout_text(), running.stderr_text())
}

/// A run in `dir` with `NOOS_9P_ADDRESS` set to `address`.
fn with_address(dir: &tempfile::TempDir, address: &str) -> Noos {
    let mut noos = Noos::in_dir(dir);
    noos.env(ENV_9P_ADDRESS, address);
    noos
}

/// A node started by `noos start` in `dir`, serving its tree on 127.0.0.1 at a free port, and
/// that port.
fn started_on_v4(dir: &tempfile::TempDir) -> (Noos, u16) {
    let port = free_port();
    let mut noos = with_address(dir, &format!("127.0.0.1:{port}"));
    stdout_of(&mut noos, &["start"]);
    (noos, port)
}

/// What `9p-token` in the node's data folder holds, newline and all.
fn token_file(config: &Config) -> String {
    let path = config.tree_token_path();
    assert_eq!(path, config.data_dir.join("9p-token"));
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

/// The token in `9p-token`, without its newline.
fn token(config: &Config) -> String {
    token_file(config).trim_end_matches('\n').to_owned()
}

/// A client of the tree on `address`, attached with the node's token.
fn tree(config: &Config, address: SocketAddr) -> Client {
    Client::connect_tcp(address, &token(config))
        .unwrap_or_else(|err| panic!("no tree served on {address}: {err}"))
}

/// `request` failed with `errno`.
#[track_caller]
fn assert_errno<T: std::fmt::Debug>(request: Result<T, Error>, errno: u32, what: &str) {
    match request {
        Err(Error::Errno(got)) => assert_eq!(got, errno, "{what}"),
        other => panic!("{what}: expected errno {errno}, got {other:?}"),
    }
}

/// Nothing accepts a connection on `address` any more.
#[track_caller]
fn refuses(address: SocketAddr) {
    assert!(
        TcpStream::connect_timeout(&address, std::time::Duration::from_secs(5)).is_err(),
        "something still listens on {address}"
    );
}

/// With `NOOS_9P_ADDRESS` at `127.0.0.1`, `[::1]` or `localhost`, a node started by `noos start`
/// serves its tree there, on every address the host stands for, until it stops.
#[test]
fn a_node_serves_its_tree_on_each_loopback_host() {
    let mut hosts = vec![("127.0.0.1", vec![v4 as fn(u16) -> SocketAddr])];
    if has_ipv6() {
        hosts.push(("[::1]", vec![v6]));
        hosts.push(("localhost", vec![v4, v6]));
    } else {
        hosts.push(("localhost", vec![v4]));
    }

    for (host, addrs) in hosts {
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let port = free_port();
        let mut noos = with_address(&home, &format!("{host}:{port}"));
        stdout_of(&mut noos, &["start"]);

        for addr in &addrs {
            let mut client = tree(noos.config(), addr(port));
            assert_eq!(client.version(), "9P2000.L", "{host}");
            assert_eq!(
                client.read_text("version").unwrap(),
                "noos-9p-v0\n",
                "{host}"
            );
        }

        stdout_of(&mut noos, &["stop"]);
        for addr in &addrs {
            refuses(addr(port));
        }
    }
}

/// A node in this terminal, `noos start --foreground`, serves its tree on the address too.
#[test]
fn a_node_in_the_foreground_serves_its_tree_too() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let port = free_port();
    let mut noos = with_address(&home, &format!("127.0.0.1:{port}"));
    let mut running = noos.args(["start", "--foreground"]).spawn();
    let config = noos.config().clone();
    crate::common::wait_until("the node to start", || node_running(&config));

    let mut client = tree(&config, v4(port));
    assert_eq!(client.read_text("version").unwrap(), "noos-9p-v0\n");
    assert_eq!(
        client.read_text("self").unwrap(),
        format!("{}\n", node_id(&config))
    );
    drop(client);

    noos.stop_node();
    running.wait();
    refuses(v4(port));
}

/// Any other value fails every command that would start the node, `noos start`, `noos start
/// --foreground` and a command that starts it in the background, with the same line, and starts
/// none. Port 0, a leading zero, other hosts, and anything around the address are all invalid.
#[test]
fn an_invalid_address_starts_no_node() {
    let values = [
        "127.0.0.1",
        "127.0.0.1:",
        ":5640",
        "localhost",
        "5640",
        "127.0.0.1:0",
        "127.0.0.1:65536",
        "127.0.0.1:05640",
        "127.0.0.1:-1",
        "127.0.0.1:+5640",
        "127.0.0.1:abc",
        "0.0.0.0:5640",
        "127.0.0.2:5640",
        "192.168.1.1:5640",
        "[::]:5640",
        "[0:0::1]:5640",
        "::1:5640",
        "[::1]5640",
        "example.com:5640",
        "LOCALHOST:5640",
        "tcp:127.0.0.1:5640",
        "127.0.0.1:5640/9p",
        " 127.0.0.1:5640",
        "127.0.0.1:5640 ",
        "127.0.0.1:5640\n",
    ];

    for value in values {
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut noos = with_address(&home, value);

        for args in [&["start"][..], &["start", "--foreground"], &["invite"]] {
            let (code, stdout, stderr) = run_to_exit(&mut noos, args);
            assert_eq!(
                stderr,
                invalid(value),
                "`noos {}` with {value:?}",
                args.join(" ")
            );
            assert_eq!(code, Some(1), "{value:?}");
            assert_eq!(stdout, "", "{value:?}");
            assert!(!node_running(noos.config()), "a node started on {value:?}");
        }

        let mut plain = Noos::in_dir(&home);
        assert_eq!(stdout_of(&mut plain, &["status"]), "not running\n");
    }
}

/// An empty `NOOS_9P_ADDRESS` is the same as none: the node starts, with no token.
#[test]
fn an_empty_address_counts_as_unset() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = with_address(&home, "");
    stdout_of(&mut noos, &["start"]);

    assert!(node_running(noos.config()));
    assert!(!noos.config().tree_token_path().exists());
}

/// A port something else listens on: one the system picks, held from the moment it is picked.
///
/// Not a [`free_port`], which lets its port go again before a test listens there: in that
/// moment another process can take it, and the test then fails on its own listen rather than
/// on what it checks.
fn taken_port() -> (TcpListener, u16) {
    hold_port(&[0])
}

/// Listen on 127.0.0.1 at the first of `candidates` this process can listen on, trying them in
/// order, and return that listener and its port. A candidate of 0 lets the system pick the port,
/// and the port returned is the one it picked.
///
/// Each candidate is tried by listening on it, and the listener that works is the one returned:
/// a port is never let go between being found free and being held, so nothing else can take it
/// in between. A candidate that can't be listened on, for any reason, is skipped.
///
/// Panics with `no port to listen on among <candidates>`, the candidates as `{:?}` shows them
/// (such as `[20000, 20001]`), when none can be listened on.
fn hold_port(candidates: &[u16]) -> (TcpListener, u16) {
    for &port in candidates {
        let Ok(listener) = TcpListener::bind(v4(port)) else {
            continue;
        };
        let held = listener.local_addr().expect("the held address").port();
        return (listener, held);
    }
    panic!("no port to listen on among {candidates:?}")
}

/// The message of the panic `run` ends in.
fn panic_message(run: impl FnOnce() + std::panic::UnwindSafe) -> String {
    let payload = std::panic::catch_unwind(run).expect_err("a panic");
    match payload.downcast::<String>() {
        Ok(message) => *message,
        Err(payload) => payload
            .downcast::<&str>()
            .map(|message| (*message).to_owned())
            .unwrap_or_default(),
    }
}

/// A port another listener holds is skipped: the port held is the next candidate's, here one the
/// system picks, and it stays held while the listener lives. The other listener keeps its port.
#[test]
fn hold_port_skips_a_port_another_listener_holds() {
    let other = TcpListener::bind(v4(0)).expect("listen on a port the system picks");
    let taken = other.local_addr().expect("its address").port();

    let (held, port) = hold_port(&[taken, 0]);

    assert_ne!(port, taken);
    assert_ne!(port, 0);
    assert_eq!(held.local_addr().expect("the held address"), v4(port));
    let again = TcpListener::bind(v4(port)).expect_err("the port is still held");
    assert_eq!(again.kind(), std::io::ErrorKind::AddrInUse, "{again}");
    assert_eq!(other.local_addr().expect("its address"), v4(taken));
}

/// A port the system picks is held as soon as `hold_port` returns, as [`taken_port`] uses it.
#[test]
fn hold_port_holds_a_port_the_system_picks() {
    let (held, port) = hold_port(&[0]);

    assert_ne!(port, 0);
    assert_eq!(held.local_addr().expect("the held address"), v4(port));
    let again = TcpListener::bind(v4(port)).expect_err("the port is held");
    assert_eq!(again.kind(), std::io::ErrorKind::AddrInUse, "{again}");
}

/// With no candidate it can listen on, `hold_port` panics and names them all.
#[test]
fn hold_port_with_no_port_to_listen_on_panics() {
    let first = TcpListener::bind(v4(0)).expect("listen on a port the system picks");
    let second = TcpListener::bind(v4(0)).expect("listen on another");
    let ports = [
        first.local_addr().expect("its address").port(),
        second.local_addr().expect("its address").port(),
    ];

    let message = panic_message(move || {
        hold_port(&ports);
    });

    assert_eq!(
        message,
        format!("no port to listen on among [{}, {}]", ports[0], ports[1])
    );
}

/// `noos start --foreground` on a port in use says it can't listen there, exits 1, and leaves
/// no node and no token.
#[test]
fn a_port_in_use_fails_a_start_in_the_foreground() {
    let (_held, port) = taken_port();
    for host in ["127.0.0.1", "localhost"] {
        let value = format!("{host}:{port}");
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut noos = with_address(&home, &value);

        let (code, stdout, stderr) = run_to_exit(&mut noos, &["start", "--foreground"]);
        assert_eq!(stderr, format!("noos: could not listen on {value}\n"));
        assert_eq!(code, Some(1));
        assert_eq!(stdout, "");
        assert!(!node_running(noos.config()));
        assert!(!noos.config().tree_token_path().exists());
    }
}

/// A command that starts the node in the background on a port in use says the node failed to
/// start, as for any start that fails, and the node's log ends with why.
#[test]
fn a_port_in_use_fails_a_start_in_the_background() {
    let (_held, port) = taken_port();
    let value = format!("127.0.0.1:{port}");

    for args in [&["start"][..], &["invite"]] {
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut noos = with_address(&home, &value);

        let output = run(&mut noos, args);
        let log = noos.config().log_path();
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("noos: the node failed to start; see {}\n", log.display()),
            "`noos {}`",
            args.join(" ")
        );
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, b"");
        assert!(!node_running(noos.config()));

        let log = std::fs::read_to_string(&log).expect("the node's log");
        assert_eq!(
            log.lines().last(),
            Some(format!("noos: could not listen on {value}").as_str()),
            "{log}"
        );
        assert!(!noos.config().tree_token_path().exists());
    }
}

/// While the node runs, `9p-token` holds 32 lowercase hex characters and a newline; a node that
/// starts again has a new one, and the token goes when the node stops. It never shows in what
/// the commands print, nor in the node's log.
#[test]
fn the_token_is_new_each_time_the_node_starts() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let port = free_port();
    let mut noos = with_address(&home, &format!("127.0.0.1:{port}"));
    let mut tokens = Vec::new();

    for _ in 0..3 {
        let output = run(&mut noos, &["start"]);
        assert!(output.status.success());
        let contents = token_file(noos.config());
        let token = contents
            .strip_suffix('\n')
            .unwrap_or_else(|| panic!("{contents:?} ends in a newline"));
        assert_eq!(token.len(), 32, "{contents:?}");
        assert!(
            token
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "{contents:?} is lowercase hex"
        );
        assert!(!tokens.contains(&contents), "a token used before");

        for output in [output, run(&mut noos, &["net"]), run(&mut noos, &["stop"])] {
            assert!(output.status.success());
            for stream in [&output.stdout, &output.stderr] {
                assert!(!String::from_utf8_lossy(stream).contains(token));
            }
        }
        assert!(
            !noos.config().tree_token_path().exists(),
            "the token is gone once the node stopped"
        );
        tokens.push(contents);
    }

    let log = std::fs::read_to_string(noos.config().log_path()).unwrap_or_default();
    for token in &tokens {
        assert!(!log.contains(token.trim_end()), "the token is in node.log");
    }
}

/// On Linux and macOS, the token is the node's user's, and only that user may read or write it.
#[cfg(unix)]
#[test]
fn the_token_is_readable_only_by_the_nodes_user() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let (noos, _port) = started_on_v4(&home);
    let user = std::fs::metadata(home.path()).unwrap().uid();

    let meta = std::fs::symlink_metadata(noos.config().tree_token_path()).unwrap();
    assert!(meta.file_type().is_file());
    assert_eq!(meta.uid(), user);
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
}

/// An attach whose attach name isn't the token fails with `EACCES`, and serves nothing after
/// it: there is no root to walk from, nor a file system to ask about.
#[test]
fn an_attach_without_the_token_fails_with_eacces() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let (noos, port) = started_on_v4(&home);
    let token = token(noos.config());

    let wrong = [
        String::new(),
        "wrong".to_owned(),
        "0".repeat(32),
        token.to_uppercase(),
        format!("{token}\n"),
        format!(" {token}"),
        token[..31].to_owned(),
        format!("{token}0"),
    ];
    for aname in &wrong {
        let mut client = Client::open_tcp(v4(port)).expect("connect");
        assert_errno(
            client.attach(aname),
            EACCES,
            &format!("attach as {aname:?}"),
        );
        let root = client.root();
        assert_errno(
            client.walk("version"),
            EBADF,
            "a walk after a failed attach",
        );
        assert_errno(client.getattr_fid(root), EBADF, "getattr after it");
        assert_errno(client.statfs_fid(root), EBADF, "statfs after it");

        // The token still works on the same connection.
        client.attach(&token).expect("attach with the token");
        assert_eq!(client.read_text("version").unwrap(), "noos-9p-v0\n");
    }

    // A token from an earlier start of the node no longer works.
    let mut noos = noos;
    stdout_of(&mut noos, &["stop"]);
    stdout_of(&mut noos, &["start"]);
    let mut client = Client::open_tcp(v4(port)).expect("connect");
    assert_errno(client.attach(&token), EACCES, "the last start's token");
}

/// With the token, the tree is the same as the one `noos.9p` serves: the same names, what the
/// commands print, a member's `ping`, and the same errors.
#[test]
fn the_tree_with_the_token_is_the_same_tree() {
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let port = free_port();
    let mut noos = joined_node(&home, &inviter);
    stdout_of(&mut noos, &["stop"]);
    noos.env(ENV_9P_ADDRESS, format!("127.0.0.1:{port}"));
    stdout_of(&mut noos, &["start"]);
    let this = node_id(noos.config());
    let member = inviter.id();
    let mut client = tree(noos.config(), v4(port));

    assert_eq!(client.list("").unwrap(), ROOT);
    assert_eq!(client.read_text("version").unwrap(), "noos-9p-v0\n");
    assert_eq!(client.read_text("self").unwrap(), format!("{this}\n"));
    let network = stdout_of(&mut noos, &["net"])
        .lines()
        .find_map(|line| line.strip_prefix("network  "))
        .and_then(|rest| rest.split_whitespace().next())
        .map(str::to_owned)
        .expect("`noos net` prints a network");
    assert_eq!(client.read_text("network").unwrap(), format!("{network}\n"));
    let mut nodes = vec![this.to_string(), member.to_string()];
    nodes.sort();
    assert_eq!(client.list("nodes").unwrap(), nodes);
    assert_eq!(
        client.list(&format!("nodes/{this}")).unwrap(),
        ["exposed", "resources"]
    );
    assert_eq!(
        client.list(&format!("nodes/{member}")).unwrap(),
        ["ping", "resources", "run"]
    );

    stdout_of(&mut noos, &["expose", "web", "tcp:127.0.0.1:8080"]);
    assert_eq!(
        client.read_text(&format!("nodes/{this}/exposed")).unwrap(),
        stdout_of(&mut noos, &["exposed"])
    );

    let ping = client
        .read_text(&format!("nodes/{member}/ping"))
        .expect("a ping");
    assert!(
        ping.starts_with(&format!("{}: ", member.fmt_short())) && ping.contains(" ms, direct"),
        "{ping:?}"
    );

    let attr = client.getattr("version").unwrap();
    assert_eq!((attr.mode, attr.size), (0o100444, 11));
    assert_eq!(client.getattr("nodes").unwrap().mode, 0o040555);

    for flags in [O_WRONLY, O_RDWR] {
        let fid = client.walk("version").unwrap();
        assert_errno(client.lopen(fid, flags), EACCES, "open version to write");
        client.clunk(fid).unwrap();
    }
    assert_errno(client.mkdir("", "new"), EACCES, "mkdir");
    assert_errno(client.unlinkat("", "version"), EACCES, "remove version");
    assert_errno(client.walk("nope"), ENOENT, "a path that isn't there");
    assert_errno(
        client.walk(&format!("nodes/{this}/ping")),
        ENOENT,
        "this node's ping",
    );
}

/// On Linux and macOS, every file reads the same on the TCP address as on `noos.9p`.
#[cfg(unix)]
#[test]
fn the_tcp_tree_reads_what_noos_9p_reads() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let (mut noos, port) = started_on_v4(&home);
    let this = node_id(noos.config());
    stdout_of(&mut noos, &["expose", "web", "tcp:127.0.0.1:8080"]);
    let mut tcp = tree(noos.config(), v4(port));
    let mut unix = Client::connect(&noos.config().tree_path()).expect("the tree on noos.9p");

    for dir in ["".to_owned(), "nodes".to_owned(), format!("nodes/{this}")] {
        assert_eq!(tcp.list(&dir).unwrap(), unix.list(&dir).unwrap(), "{dir:?}");
    }
    for file in [
        "version".to_owned(),
        "self".to_owned(),
        "network".to_owned(),
        format!("nodes/{this}/exposed"),
    ] {
        assert_eq!(
            tcp.read(&file).unwrap(),
            unix.read(&file).unwrap(),
            "{file}"
        );
        assert_eq!(
            tcp.getattr(&file).unwrap(),
            unix.getattr(&file).unwrap(),
            "{file}"
        );
    }
}

/// Without `NOOS_9P_ADDRESS` there is no `9p-token`, and one a node that was killed left behind
/// goes when the next starts.
#[test]
fn without_an_address_there_is_no_token() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = Noos::in_dir(&home);
    noos.config().create_data_dir().expect("the data folder");
    std::fs::write(
        noos.config().tree_token_path(),
        "0123456789abcdef0123456789abcdef\n",
    )
    .expect("a leftover token");

    stdout_of(&mut noos, &["start"]);
    assert!(node_running(noos.config()));
    assert!(!noos.config().tree_token_path().exists());
}

/// Without `NOOS_9P_ADDRESS` the node listens on no TCP port at all, and with it, it listens on
/// the one it was given: the node's own sockets, from `/proc`, that are listening.
#[cfg(target_os = "linux")]
#[test]
fn without_an_address_nothing_listens_on_tcp() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = Noos::in_dir(&home);
    stdout_of(&mut noos, &["start"]);
    assert_eq!(listening_ports(noos.config()), Vec::<u16>::new());
    stdout_of(&mut noos, &["stop"]);

    let (noos, port) = started_on_v4(&home);
    assert_eq!(listening_ports(noos.config()), [port]);
}

/// The TCP ports the node running in `config`'s data folder listens on.
#[cfg(target_os = "linux")]
fn listening_ports(config: &Config) -> Vec<u16> {
    let nodes = crate::common::node_processes(config);
    assert_eq!(nodes.len(), 1, "one node runs: {nodes:?}");
    let pid = nodes[0].pid;

    // The node's sockets, by inode: each is a link to `socket:[<inode>]` among its files.
    let mut inodes = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/{pid}/fd")).expect("the node's files") {
        let Ok(target) = std::fs::read_link(entry.expect("a file").path()) else {
            continue;
        };
        let target = target.to_string_lossy().into_owned();
        if let Some(inode) = target
            .strip_prefix("socket:[")
            .and_then(|rest| rest.strip_suffix(']'))
        {
            inodes.push(inode.to_owned());
        }
    }

    // Each TCP socket on the machine: its local address, state and inode. `0A` is listening.
    let mut ports = Vec::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (local, state, inode) = (fields[1], fields[3], fields[9]);
            if state == "0A" && inodes.iter().any(|ours| ours == inode) {
                let port = local.rsplit(':').next().expect("a port");
                ports.push(u16::from_str_radix(port, 16).expect("a hex port"));
            }
        }
    }
    ports.sort();
    ports.dedup();
    ports
}
