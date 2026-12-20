use std::{process::Output, thread, time::Duration};

use noos_node::{ENV_TEST_HOSTNAME, NodeId, NodeName};
use tempfile::TempDir;

use crate::{
    common::{
        Inviter, LocalNode, Noos, help_section, listed, network, node_id, node_running, noos,
        test_run_program, wait_until,
    },
    tcp::{Server, echoes, first_connection, free_port, stop_quietly, v4},
};

fn not_valid(name: &str) -> String {
    format!(
        "noos: '{name}' is not a valid name; it takes 1 to 32 lowercase letters, digits and -, \
         not starting or ending with -\n"
    )
}

fn names_more_than_one(name: &str, nodes: &[NodeId]) -> String {
    let mut nodes: Vec<String> = nodes.iter().map(NodeId::to_string).collect();
    nodes.sort();
    format!(
        "noos: '{name}' names more than one node: {}\n",
        nodes.join(", ")
    )
}

fn run(noos: &mut Noos, args: &[&str]) -> Output {
    noos.reset_args()
        .args(args)
        .output()
        .expect("run the noos binary")
}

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

#[track_caller]
fn fails(noos: &mut Noos, args: &[&str], code: i32, stderr: &str) {
    let output = run(noos, args);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        stderr,
        "`noos {}`",
        args.join(" ")
    );
    assert_eq!(
        output.status.code(),
        Some(code),
        "`noos {}`",
        args.join(" ")
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "",
        "`noos {}` printed",
        args.join(" ")
    );
}

fn on_host(hostname: &str) -> Noos {
    let mut noos = Noos::new();
    noos.env(ENV_TEST_HOSTNAME, hostname);
    noos
}

fn inviter_on_host(hostname: &str) -> Inviter {
    let hostname = hostname.to_owned();
    Inviter::spawn_with(|config| config.test_hostname = Some(hostname))
}

fn self_row(noos: &mut Noos) -> String {
    stdout_of(noos, &["net"])
        .lines()
        .find(|line| line.starts_with("self "))
        .unwrap_or_else(|| panic!("`noos net` has a self row"))
        .to_owned()
}

fn member_row(noos: &mut Noos, node: NodeId) -> Option<String> {
    let prefix = format!("member   {node}  ");
    stdout_of(noos, &["net"])
        .lines()
        .find(|line| line.starts_with(&prefix))
        .map(str::to_owned)
}

fn name_column(row: &str) -> String {
    row.rsplit("  ")
        .next()
        .expect("a row has columns")
        .to_owned()
}

fn until_member_named(noos: &mut Noos, node: NodeId, name: &str) {
    wait_until(&format!("`noos net` to name {node} {name}"), || {
        member_row(noos, node).is_some_and(|row| name_column(&row) == name)
    });
}

fn until_known(node: &LocalNode, named: NodeId, name: Option<&str>) {
    wait_until(&format!("{} to name {named} {name:?}", node.id()), || {
        let known = node.names();
        let found = known
            .iter()
            .find(|(node, _)| *node == named)
            .map(|(_, name)| name.as_str());
        found == name
    });
}

struct TwoNamed {
    run: Noos,
    _home: TempDir,
    inviter: Inviter,
    this: NodeId,
}

impl TwoNamed {
    fn start() -> Self {
        let inviter = inviter_on_host("desktop");
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut run = Noos::in_dir(&home);
        run.env(ENV_TEST_HOSTNAME, "laptop");
        stdout_of(&mut run, &["join", &inviter.invite().to_string()]);
        let this = node_id(run.config());

        until_member_named(&mut run, inviter.id(), "desktop");
        until_known(inviter.node(), this, Some("laptop"));

        Self {
            run,
            _home: home,
            inviter,
            this,
        }
    }

    fn member(&self) -> NodeId {
        self.inviter.id()
    }
}

struct Member {
    node: LocalNode,
    _home: TempDir,
}

impl Member {
    fn join(inviter: &Inviter, hostname: &str) -> Self {
        let home = tempfile::tempdir().expect("a member's NOOS_HOME");
        let hostname = hostname.to_owned();
        let node = LocalNode::in_dir_with(&home, |config| {
            config.test_hostname = Some(hostname);
        });
        node.join(inviter);
        Self { node, _home: home }
    }

    fn id(&self) -> NodeId {
        self.node.id()
    }
}

#[test]
fn name_prints_the_name_the_hostname_gave_the_node() {
    let mut run = on_host("My_Laptop.local");
    assert!(!node_running(run.config()), "no node before the command");

    assert_eq!(stdout_of(&mut run, &["name"]), "my-laptop-local\n");
    assert!(
        node_running(run.config()),
        "`noos name` started the node, and left it running",
    );
}

#[test]
fn a_hostname_that_leaves_nothing_gives_no_name() {
    let mut run = on_host("...");

    assert_eq!(stdout_of(&mut run, &["name"]), "");
}

#[test]
fn an_unnamed_node_takes_its_name_from_the_machines_hostname() {
    let hostname = machine_hostname();
    let expected = match NodeName::from_hostname(&hostname) {
        Some(name) => format!("{name}\n"),
        None => String::new(),
    };

    let mut run = Noos::new();
    assert_eq!(
        stdout_of(&mut run, &["name"]),
        expected,
        "the hostname is {hostname:?}"
    );
}

fn machine_hostname() -> String {
    let text = if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/sys/kernel/hostname").expect("read the hostname")
    } else {
        let output = std::process::Command::new("hostname")
            .output()
            .expect("run hostname");
        assert!(output.status.success(), "`hostname` failed: {output:?}");
        String::from_utf8(output.stdout).expect("a UTF-8 hostname")
    };
    text.trim().to_owned()
}

#[test]
fn name_sets_and_clears_the_name() {
    let mut run = on_host("laptop");

    assert_eq!(stdout_of(&mut run, &["name", "studio"]), "");
    assert_eq!(stdout_of(&mut run, &["name"]), "studio\n");

    assert_eq!(stdout_of(&mut run, &["name", "studio-2"]), "");
    assert_eq!(stdout_of(&mut run, &["name"]), "studio-2\n");

    assert_eq!(stdout_of(&mut run, &["name", "--clear"]), "");
    assert_eq!(stdout_of(&mut run, &["name"]), "");

    assert_eq!(stdout_of(&mut run, &["name", "--clear"]), "");
    assert_eq!(stdout_of(&mut run, &["name"]), "");
}

#[test]
fn names_at_the_limits_are_taken() {
    let mut run = on_host("laptop");

    for name in ["a", "0", "a--b", "abcdefghijklmnopqrstuvwxyz012345"] {
        assert_eq!(stdout_of(&mut run, &["name", name]), "");
        assert_eq!(stdout_of(&mut run, &["name"]), format!("{name}\n"));
    }
}

#[test]
fn a_name_that_was_set_is_kept_across_restarts() {
    let mut run = on_host("alpha");
    stdout_of(&mut run, &["name", "studio"]);
    stdout_of(&mut run, &["stop"]);

    run.env(ENV_TEST_HOSTNAME, "beta");
    assert_eq!(stdout_of(&mut run, &["name"]), "studio\n");
}

#[test]
fn a_name_that_was_cleared_stays_cleared_across_restarts() {
    let mut run = on_host("alpha");
    stdout_of(&mut run, &["name", "--clear"]);
    stdout_of(&mut run, &["stop"]);

    assert_eq!(stdout_of(&mut run, &["name"]), "", "the same hostname");

    stdout_of(&mut run, &["stop"]);
    run.env(ENV_TEST_HOSTNAME, "beta");
    assert_eq!(stdout_of(&mut run, &["name"]), "", "another hostname");
}

#[test]
fn an_unset_name_follows_the_hostname_at_each_start() {
    let mut run = on_host("alpha");
    assert_eq!(stdout_of(&mut run, &["name"]), "alpha\n");
    stdout_of(&mut run, &["stop"]);

    run.env(ENV_TEST_HOSTNAME, "Beta");
    assert_eq!(stdout_of(&mut run, &["name"]), "beta\n");
}

#[test]
fn a_name_that_is_not_valid_is_a_usage_error() {
    let cases: &[(&[&str], &str)] = &[
        (&["Forge"], "Forge"),
        (&["forge-"], "forge-"),
        (&["--", "-forge"], "-forge"),
        (&["-"], "-"),
        (&[""], ""),
        (&["my_box"], "my_box"),
        (&["box.local"], "box.local"),
        (&["my box"], "my box"),
        (&["café"], "café"),
        (&["forge:web"], "forge:web"),
        (
            &["abcdefghijklmnopqrstuvwxyz0123456"],
            "abcdefghijklmnopqrstuvwxyz0123456",
        ),
    ];

    for (tokens, name) in cases {
        let mut run = on_host("laptop");
        let mut args = vec!["name"];
        args.extend_from_slice(tokens);
        fails(&mut run, &args, 2, &not_valid(name));

        assert!(
            !node_running(run.config()),
            "`noos {}` started a node",
            args.join(" "),
        );
        assert!(
            !run.config().data_dir.exists(),
            "`noos {}` created {:?}",
            args.join(" "),
            run.config().data_dir,
        );
    }
}

#[test]
fn a_name_that_is_not_valid_changes_nothing() {
    let mut run = on_host("laptop");
    stdout_of(&mut run, &["name", "studio"]);

    fails(&mut run, &["name", "Studio"], 2, &not_valid("Studio"));

    assert_eq!(stdout_of(&mut run, &["name"]), "studio\n");
}

#[test]
fn a_name_with_clear_is_a_usage_error() {
    for args in [
        &["name", "studio", "--clear"][..],
        &["name", "--clear", "studio"],
    ] {
        let mut node = on_host("laptop");
        let output = run(&mut node, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.starts_with("error: "), "clap's format: {stderr}");
        assert!(stderr.contains("cannot be used with"), "{stderr}");
        assert_eq!(output.stdout, b"");
        assert!(!node_running(node.config()), "{args:?} started a node");
    }
}

#[test]
fn help_lists_name_between_leave_and_net() {
    let output = noos().arg("--help").output().expect("run the noos binary");
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).expect("UTF-8 help");

    assert!(
        help.lines()
            .any(|line| line == "  name         Show or set this node's name"),
        "`noos --help` lists `name` aligned with the other commands:\n{help}",
    );
    let names: Vec<String> = help_section(&help, "Commands:")
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let at = names
        .iter()
        .position(|name| name == "name")
        .expect("name is listed");
    assert_eq!(
        (names[at - 1].as_str(), names[at + 1].as_str()),
        ("leave", "net"),
        "{names:?}"
    );
}

#[test]
fn net_ends_each_row_with_the_name() {
    let mut nodes = TwoNamed::start();
    let this = nodes.this;
    let member = nodes.member();

    assert_eq!(self_row(&mut nodes.run), format!("self     {this}  laptop"));
    let row = member_row(&mut nodes.run, member).expect("the inviter is listed");
    assert!(
        row.starts_with(&format!("member   {member}  ")) && row.ends_with("  desktop"),
        "{row:?}"
    );
    assert_eq!(row.split_whitespace().count(), 4, "{row:?}");
}

#[test]
fn net_shows_a_node_with_no_name_as_a_dash() {
    let inviter = inviter_on_host("desktop");
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&home);
    run.env(ENV_TEST_HOSTNAME, "...");
    stdout_of(&mut run, &["join", &inviter.invite().to_string()]);
    let this = node_id(run.config());
    let member = inviter.id();
    until_member_named(&mut run, member, "desktop");

    assert_eq!(self_row(&mut run), format!("self     {this}  -"));

    inviter.node().set_name(None);
    until_member_named(&mut run, member, "-");
    assert_eq!(
        member_row(&mut run, member),
        Some(format!("member   {member}  -  -"))
    );
}

#[test]
fn members_learn_a_name_and_its_changes_within_10_seconds() {
    let mut nodes = TwoNamed::start();
    let this = nodes.this;
    let member = nodes.member();

    stdout_of(&mut nodes.run, &["name", "studio"]);
    until_known(nodes.inviter.node(), this, Some("studio"));

    stdout_of(&mut nodes.run, &["name", "--clear"]);
    until_known(nodes.inviter.node(), this, None);

    nodes.inviter.node().set_name(Some("tower"));
    until_member_named(&mut nodes.run, member, "tower");

    nodes.inviter.node().set_name(None);
    until_member_named(&mut nodes.run, member, "-");
}

#[test]
fn a_member_that_was_offline_learns_a_name_when_it_next_reaches_the_node() {
    let mut nodes = TwoNamed::start();
    let member = nodes.member();

    stdout_of(&mut nodes.run, &["stop"]);
    nodes.inviter.node().set_name(Some("tower"));
    stdout_of(&mut nodes.run, &["start"]);

    until_member_named(&mut nodes.run, member, "tower");
}

#[test]
fn ping_takes_a_name() {
    let mut nodes = TwoNamed::start();
    let member = nodes.member();

    let line = stdout_of(&mut nodes.run, &["ping", "desktop"]);
    assert!(
        line.starts_with(&format!("{}: ", member.fmt_short()))
            && line.ends_with(" ms, direct, post-quantum\n"),
        "{line:?}"
    );
}

#[test]
fn accept_runs_takes_a_name() {
    let mut nodes = TwoNamed::start();
    let member = nodes.member();

    assert_eq!(
        stdout_of(&mut nodes.run, &["accept-runs", "add", "desktop"]),
        ""
    );
    assert_eq!(
        stdout_of(&mut nodes.run, &["accept-runs"]),
        format!("{member}\n")
    );

    assert_eq!(
        stdout_of(&mut nodes.run, &["accept-runs", "remove", "desktop"]),
        ""
    );
    assert_eq!(stdout_of(&mut nodes.run, &["accept-runs"]), "");
}

#[test]
fn run_takes_a_name() {
    let mut nodes = TwoNamed::start();
    nodes.inviter.node().accept_runs(nodes.this);

    let program = test_run_program().display().to_string();
    let output = run(
        &mut nodes.run,
        &[
            "run", "desktop", "--", &program, "out", "hello", "exit", "3",
        ],
    );

    assert_eq!(String::from_utf8_lossy(&output.stdout), "hello\n");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    assert_eq!(output.status.code(), Some(3));
}

#[test]
fn forward_takes_a_name() {
    let mut nodes = TwoNamed::start();
    let theirs = free_port();
    let _their_server = Server::echo(v4(theirs));
    nodes
        .inviter
        .node()
        .expose_tcp("web", &format!("tcp:127.0.0.1:{theirs}"));
    let ours = free_port();
    let _our_server = Server::echo(v4(ours));
    stdout_of(
        &mut nodes.run,
        &["expose", "api", &format!("tcp:127.0.0.1:{ours}")],
    );

    for (target, what) in [
        ("desktop:web", "the member's"),
        ("laptop:api", "this node's"),
    ] {
        let local = free_port();
        let running = nodes
            .run
            .reset_args()
            .args(["forward", target, &format!("tcp:127.0.0.1:{local}")])
            .spawn();
        let mut stream = first_connection(v4(local), std::net::TcpStream::connect);

        echoes(&mut stream, format!("through {what} socket").as_bytes());
        drop(stream);
        stop_quietly(running);
    }
}

#[test]
fn connect_takes_a_name() {
    let mut nodes = TwoNamed::start();
    let theirs = free_port();
    let _their_server = Server::echo(v4(theirs));
    nodes
        .inviter
        .node()
        .expose_tcp("web", &format!("tcp:127.0.0.1:{theirs}"));

    let mut command = nodes
        .run
        .reset_args()
        .args(["connect", "desktop:web"])
        .std_command();
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().expect("run noos connect");
    let mut stdin = child.stdin.take().expect("its standard input");
    std::io::Write::write_all(&mut stdin, b"through the member's socket").expect("write stdin");
    drop(stdin);
    let output = child.wait_with_output().expect("wait for noos connect");

    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    assert_eq!(output.stdout, b"through the member's socket");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn remove_takes_a_name() {
    let mut nodes = TwoNamed::start();
    let member = nodes.member();

    assert_eq!(stdout_of(&mut nodes.run, &["remove", "desktop"]), "");

    assert!(
        !listed(&network(nodes.run.config())).contains(&member),
        "the member is removed"
    );
    assert_eq!(member_row(&mut nodes.run, member), None);
}

#[test]
fn a_name_no_node_has_fails_as_an_unknown_node_id_does() {
    let mut nodes = TwoNamed::start();
    let program = test_run_program().display().to_string();
    let not_member = "noos: ghost is not a member of this network\n";
    let local = format!("tcp:127.0.0.1:{}", free_port());

    fails(&mut nodes.run, &["ping", "ghost"], 1, not_member);
    fails(&mut nodes.run, &["remove", "ghost"], 1, not_member);
    fails(
        &mut nodes.run,
        &["accept-runs", "add", "ghost"],
        1,
        not_member,
    );
    fails(
        &mut nodes.run,
        &["accept-runs", "remove", "ghost"],
        1,
        "noos: ghost is not allowed to run commands on this node\n",
    );
    fails(
        &mut nodes.run,
        &["run", "ghost", "--", &program, "exit", "0"],
        255,
        not_member,
    );
    fails(
        &mut nodes.run,
        &["forward", "ghost:web", &local],
        1,
        not_member,
    );

    assert!(listed(&network(nodes.run.config())).contains(&nodes.member()));
    assert_eq!(stdout_of(&mut nodes.run, &["accept-runs"]), "");
}

#[test]
fn removing_a_name_with_no_network_says_there_is_no_network() {
    let mut run = on_host("laptop");

    fails(
        &mut run,
        &["remove", "ghost"],
        1,
        "noos: this node is not in a network\n",
    );
}

#[test]
fn a_name_more_than_one_member_has_is_refused() {
    let mut nodes = TwoNamed::start();
    let twin = Member::join(&nodes.inviter, "desktop");
    let both = [nodes.member(), twin.id()];
    until_member_named(&mut nodes.run, twin.id(), "desktop");

    let refused = names_more_than_one("desktop", &both);
    let program = test_run_program().display().to_string();
    let local = format!("tcp:127.0.0.1:{}", free_port());
    for args in [
        &["ping", "desktop"][..],
        &["remove", "desktop"],
        &["accept-runs", "add", "desktop"],
        &["accept-runs", "remove", "desktop"],
        &["run", "desktop", "--", &program, "exit", "0"],
        &["forward", "desktop:web", &local],
    ] {
        fails(&mut nodes.run, args, 1, &refused);
    }

    let members = listed(&network(nodes.run.config()));
    assert!(
        both.iter().all(|node| members.contains(node)),
        "nothing was removed: {members:?}"
    );
    assert_eq!(stdout_of(&mut nodes.run, &["accept-runs"]), "");
}

#[test]
fn a_name_this_node_and_a_member_have_is_refused() {
    let mut nodes = TwoNamed::start();
    stdout_of(&mut nodes.run, &["name", "desktop"]);
    let refused = names_more_than_one("desktop", &[nodes.this, nodes.member()]);

    fails(&mut nodes.run, &["ping", "desktop"], 1, &refused);
}

#[test]
fn a_member_on_the_previous_release_is_shown_without_a_name() {
    let mut nodes = TwoNamed::start();
    let home = tempfile::tempdir().expect("the old member's NOOS_HOME");
    let old = LocalNode::in_dir_with(&home, |config| {
        config.test_hostname = Some("old-box".to_owned());
        config.withhold(noos_node::Shared::Names);
    });
    let code = stdout_of(&mut nodes.run, &["invite"]);
    old.block_on(async {
        let mut client = noos_node::Client::connect(old.config())
            .await
            .expect("connect to the old member");
        client
            .join(&code.trim_end().parse().expect("an invite"))
            .await
            .expect("the old member joins");
    });
    let this = nodes.this;
    wait_until("the old member to list this node", || {
        listed(&network(old.config())).contains(&this)
    });
    let member = nodes.member();
    nodes.inviter.node().set_name(Some("tower"));
    until_member_named(&mut nodes.run, member, "tower");
    thread::sleep(Duration::from_secs(3));

    let row = member_row(&mut nodes.run, old.id()).expect("the old member is listed");
    assert_eq!(name_column(&row), "-", "listed with no name: {row:?}");
    let line = stdout_of(&mut nodes.run, &["ping", &old.id().to_string()]);
    assert!(line.ends_with(" ms, direct, post-quantum\n"), "{line:?}");
    assert_eq!(
        name_column(&member_row(&mut nodes.run, old.id()).expect("still listed")),
        "-",
        "still no name once it was reached"
    );
}
