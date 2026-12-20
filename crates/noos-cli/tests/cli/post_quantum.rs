//! The key exchange of the connections between nodes: X25519MLKEM768 between two nodes on this
//! version, whatever the connection carries, and X25519 with a node on noos 0.1.14, which still
//! joins, lists, pings, shares, removes and forwards as before.
//!
//! The node under test is the `noos` binary's. The other nodes are nodes inside the test
//! ([`Inviter`], [`LocalNode`]), and a node on 0.1.14 is one of those with
//! `Config::post_quantum` turned off: the only thing that differs on the wire between that
//! release and this one.
//!
//! Only `noos ping` shows the key exchange, so the other connections are checked through
//! `NOOS_TEST_KEY_EXCHANGES`: each node writes there the ALPN and the key exchange of every
//! connection it makes or takes.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use noos_node::{Client, ENV_TEST_KEY_EXCHANGES, NodeId};
use predicates::str::contains;
use tempfile::TempDir;

use crate::common::{
    Inviter, LocalNode, Noos, block_on, joined_node, listed, network, node_id, noos, wait_until,
};
use crate::tcp::{Server, echoes, forward, free_port, stop_quietly, v4};

/// Every protocol a connection between two nodes carries: joining, membership (which pings
/// travel on), hardware, usage, removals, forwarded sockets and the names of exposed sockets.
const ALPNS: [&str; 7] = [
    "noos/join/2",
    "noos/member/2",
    "noos/resources/1",
    "noos/usage/1",
    "noos/removals/1",
    "noos/forward/1",
    "noos/services/1",
];

/// How long a test waits for every protocol to have been used: usage is given every 10 seconds,
/// starting 10 seconds after a node starts.
const ALL_USED_WITHIN: Duration = Duration::from_secs(40);

/// The connections a node wrote to its key exchange log, as `(ALPN, key exchange)`.
fn logged(path: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .map(|line| {
            let (alpn, group) = line
                .split_once(' ')
                .unwrap_or_else(|| panic!("`<ALPN> <key exchange>`, got {line:?}"));
            (alpn.to_owned(), group.to_owned())
        })
        .collect()
}

/// Wait until the log at `path` holds a connection on every protocol in [`ALPNS`], and return it.
fn until_every_protocol(path: &Path) -> Vec<(String, String)> {
    let deadline = Instant::now() + ALL_USED_WITHIN;
    loop {
        let connections = logged(path);
        let missing: Vec<_> = ALPNS
            .iter()
            .filter(|alpn| !connections.iter().any(|(used, _)| used == *alpn))
            .collect();
        if missing.is_empty() {
            return connections;
        }
        assert!(
            Instant::now() < deadline,
            "no connection on {missing:?} within {ALL_USED_WITHIN:?}: {connections:?}",
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Assert that every connection in `connections` agreed its keys with `group`.
fn all_agreed_with(connections: &[(String, String)], group: &str, whose: &str) {
    assert!(!connections.is_empty(), "{whose} logged no connection");
    for (alpn, used) in connections {
        assert_eq!(used, group, "{whose}'s connection on {alpn}");
    }
}

/// `noos ping <node>`'s one line, after checking it exited 0 and said nothing on stderr.
fn ping_line(run: &mut Noos, node: NodeId) -> String {
    let output = run
        .reset_args()
        .args(["ping", &node.to_string()])
        .output()
        .expect("run the noos binary");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "`noos ping` failed: {stderr}");
    assert_eq!(stderr, "", "`noos ping` said something");

    String::from_utf8(output.stdout).expect("UTF-8 output")
}

/// Whether `line` is `<short id>: <whole>.<tenth> ms, <rest>\n` for `node`, and its `<rest>`.
fn after_the_time(line: &str, node: NodeId) -> String {
    let body = line
        .strip_suffix('\n')
        .unwrap_or_else(|| panic!("one line ending in a newline: {line:?}"));
    let rest = body
        .strip_prefix(&format!("{}: ", node.fmt_short()))
        .unwrap_or_else(|| panic!("{line:?} names {}", node.fmt_short()));
    let (ms, rest) = rest
        .split_once(" ms, ")
        .unwrap_or_else(|| panic!("{line:?} gives a time in ms"));
    let (whole, tenths) = ms
        .split_once('.')
        .unwrap_or_else(|| panic!("{line:?}: one decimal place"));
    assert!(
        !whole.is_empty()
            && whole.bytes().all(|b| b.is_ascii_digit())
            && tenths.len() == 1
            && tenths.bytes().all(|b| b.is_ascii_digit()),
        "{line:?}: milliseconds with one decimal place",
    );

    rest.to_owned()
}

/// `noos` with its node's key exchange log at `log`.
fn logging(home: &TempDir, log: &Path) -> Noos {
    let mut run = Noos::in_dir(home);
    run.env(ENV_TEST_KEY_EXCHANGES, log);
    run
}

/// A log file in `dir` named `name`.
fn log_in(dir: &TempDir, name: &str) -> PathBuf {
    dir.path().join(name)
}

/// A ping over a connection two nodes on this version made ends `, post-quantum`.
#[test]
fn a_ping_over_a_post_quantum_connection_says_so() {
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &inviter);

    let line = ping_line(&mut run, inviter.id());

    assert_eq!(after_the_time(&line, inviter.id()), "direct, post-quantum");
}

/// A ping to a node on 0.1.14 prints its line as before, with no `, post-quantum`.
#[test]
fn a_ping_to_a_node_on_0_1_14_prints_its_line_as_before() {
    let old = Inviter::spawn_with(|config| config.post_quantum = false);
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = joined_node(&home, &old);

    let line = ping_line(&mut run, old.id());

    assert_eq!(after_the_time(&line, old.id()), "direct");
}

/// `noos ping --help` says what `post-quantum` means.
#[test]
fn ping_help_says_what_post_quantum_means() {
    noos()
        .args(["ping", "--help"])
        .assert()
        .success()
        .stdout(contains(
            "`post-quantum` at the end means the connection's keys were agreed with a \
             post-quantum key exchange.",
        ));
}

/// Two nodes on this version agree the keys of every connection between them with
/// X25519MLKEM768, whatever it carries: joining, membership and pings, hardware, usage, removals
/// and forwarded sockets, whichever end dialled.
#[test]
fn every_connection_between_two_nodes_on_this_version_is_post_quantum() {
    let logs = tempfile::tempdir().expect("temp folder for the logs");
    let inviter_log = log_in(&logs, "inviter");
    let noos_log = log_in(&logs, "noos");

    let port = free_port();
    let _server = Server::echo(v4(port));
    let inviter = Inviter::spawn_with(|config| config.key_exchange_log = Some(inviter_log.clone()));
    inviter
        .node()
        .expose_tcp("web", &format!("tcp:127.0.0.1:{port}"));
    let third_home = tempfile::tempdir().expect("temp NOOS_HOME for a third node");
    let third = LocalNode::in_dir(&third_home);
    third.join(&inviter);

    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = logging(&home, &noos_log);
    run.args(["join", &inviter.invite().to_string()])
        .assert()
        .success();
    wait_until("the noos node to list both members", || {
        let members = listed(&network(run.config()));
        members.contains(&inviter.id()) && members.contains(&third.id())
    });

    let line = ping_line(&mut run, inviter.id());
    assert_eq!(after_the_time(&line, inviter.id()), "direct, post-quantum");

    let local = free_port();
    let (running, mut stream) = forward(
        &mut run,
        inviter.id(),
        "web",
        &format!("tcp:127.0.0.1:{local}"),
        v4(local),
    );
    echoes(&mut stream, b"hello");
    drop(stream);
    stop_quietly(running);

    run.reset_args()
        .args(["remove", &third.id().to_string()])
        .assert()
        .success();

    let connections = until_every_protocol(&noos_log);
    all_agreed_with(&connections, "X25519MLKEM768", "the noos node");
    all_agreed_with(&logged(&inviter_log), "X25519MLKEM768", "the inviter");
}

/// A node on 0.1.14 falls back to X25519 on every connection, and joins, lists, pings, shares
/// hardware and usage, removes members and forwards sockets with a node on this version as
/// before. Invites made by either version work with the other.
#[test]
fn a_node_on_0_1_14_falls_back_to_x25519_and_works_as_before() {
    let logs = tempfile::tempdir().expect("temp folder for the logs");
    let old_log = log_in(&logs, "old");
    let noos_log = log_in(&logs, "noos");

    let port = free_port();
    let _server = Server::echo(v4(port));
    let old = Inviter::spawn_with(|config| {
        config.post_quantum = false;
        config.key_exchange_log = Some(old_log.clone());
    });
    old.node()
        .expose_tcp("web", &format!("tcp:127.0.0.1:{port}"));

    // This version joins with a code from 0.1.14.
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = logging(&home, &noos_log);
    run.args(["join", &old.invite().to_string()])
        .assert()
        .success();
    let this = node_id(run.config());

    // 0.1.14 joins with a code `noos invite` printed.
    let output = run
        .reset_args()
        .arg("invite")
        .output()
        .expect("run noos invite");
    assert!(output.status.success(), "`noos invite` failed: {output:?}");
    let code: noos_node::Invite = String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .parse()
        .expect("`noos invite` prints a code");
    let third_home = tempfile::tempdir().expect("temp NOOS_HOME for a third node");
    let third = LocalNode::in_dir_with(&third_home, |config| config.post_quantum = false);
    third.block_on(async {
        let mut client = Client::connect(third.config())
            .await
            .expect("connect to the third node");
        client
            .join(&code)
            .await
            .expect("join with the printed code");
    });

    wait_until("every node to list the others", || {
        let members = listed(&network(run.config()));
        members.contains(&old.id())
            && members.contains(&third.id())
            && listed(&network(old.config())).contains(&this)
            && listed(&network(third.config())).contains(&this)
    });

    let net = run.reset_args().arg("net").output().expect("run noos net");
    assert!(net.status.success(), "{net:?}");
    let net = String::from_utf8_lossy(&net.stdout);
    assert!(net.contains(&old.id().to_string()), "{net}");
    assert!(net.contains(&third.id().to_string()), "{net}");

    for member in [old.id(), third.id()] {
        let line = ping_line(&mut run, member);
        assert_eq!(after_the_time(&line, member), "direct");
    }

    hardware_and_usage_arrive(&run, &old, this);

    let local = free_port();
    let (running, mut stream) = forward(
        &mut run,
        old.id(),
        "web",
        &format!("tcp:127.0.0.1:{local}"),
        v4(local),
    );
    echoes(&mut stream, b"hello");
    drop(stream);
    stop_quietly(running);

    run.reset_args()
        .args(["remove", &third.id().to_string()])
        .assert()
        .success();
    wait_until("the old node to learn of the removal", || {
        !listed(&network(old.config())).contains(&third.id())
    });

    let connections = until_every_protocol(&noos_log);
    all_agreed_with(&connections, "X25519", "the noos node");
    all_agreed_with(&logged(&old_log), "X25519", "the old node");
}

/// The hardware of `run`'s node, `this`, and of `old`'s arrives at the other, and the usage of
/// `old`'s at `run`'s where the old node can measure its free memory.
fn hardware_and_usage_arrive(run: &Noos, old: &Inviter, this: NodeId) {
    wait_until("the hardware of the old node to arrive", || {
        let resources = block_on(async {
            let mut client = Client::connect(run.config()).await.expect("connect");
            client.resources().await.expect("this node's resources")
        });
        resources
            .members
            .iter()
            .any(|member| member.node == old.id() && member.hardware.is_some())
    });
    wait_until("this node's hardware to arrive at the old node", || {
        let resources = old.node().block_on(async {
            let mut client = Client::connect(old.config()).await.expect("connect");
            client.resources().await.expect("the old node's resources")
        });
        resources
            .members
            .iter()
            .any(|member| member.node == this && member.hardware.is_some())
    });
    #[cfg(unix)]
    {
        let deadline = Instant::now() + ALL_USED_WITHIN;
        loop {
            let resources = block_on(async {
                let mut client = Client::connect(run.config()).await.expect("connect");
                client.resources().await.expect("this node's resources")
            });
            let arrived = resources
                .members
                .iter()
                .any(|member| member.node == old.id() && member.usage.free.is_some());
            if arrived {
                break;
            }
            assert!(Instant::now() < deadline, "no usage from the old node");
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// A node keeps the node ID its key from 0.1.14 gives: the key file is read as it was written.
#[test]
fn a_node_keeps_its_node_id_from_0_1_14() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&home);
    let config = run.config().clone();
    config.create_data_dir().expect("create the data directory");
    let seed = [0x2a; 32];
    std::fs::write(config.secret_key_path(), seed).expect("write the key as 0.1.14 did");
    let expected = NodeId::from(iroh::SecretKey::from_bytes(&seed).public());

    run.arg("start").assert().success();

    assert_eq!(node_id(&config), expected);
}
