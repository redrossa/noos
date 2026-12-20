//! `noos net name`: the name every member of a network shares, which `noos net name` prints, sets
//! and clears, and which `noos net` ends its `network` row with.
//!
//! This node is the `noos` binary's; the members are nodes inside the test ([`Inviter`],
//! [`LocalNode`]). A member with [`noos_node::Shared::NetworkName`] withheld stands in for a
//! node on noos 0.1.40, which has no network names. Every address here is a TCP address or none,
//! so the tests run on Windows too.

use std::{process::Output, thread, time::Duration};

use tempfile::TempDir;

use crate::common::{
    Inviter, LocalNode, Noos, help_section, listed, network, node_id, node_running, wait_until,
};

/// How long a test watches a node to see that a name does *not* reach it: past the time a name
/// takes to travel between two members that reach each other.
const QUIET: Duration = Duration::from_secs(3);

/// What `noos net name <NAME>` says, on stderr, for a name that isn't valid.
fn not_valid(name: &str) -> String {
    format!(
        "noos: '{name}' is not a valid name; it takes 1 to 32 lowercase letters, digits and -, \
         not starting or ending with -\n"
    )
}

/// What a command says, on stderr, on a node in no network.
const NOT_IN_A_NETWORK: &str = "noos: this node is not in a network\n";

/// What `noos <args>` exited with, printed and said.
fn run(noos: &mut Noos, args: &[&str]) -> Output {
    noos.reset_args()
        .args(args)
        .output()
        .expect("run the noos binary")
}

/// Run `noos <args>` and expect it to exit 0 and say nothing on stderr. Returns its stdout.
#[track_caller]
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

/// Expect `noos <args>` to exit with `code`, print nothing, and say exactly `stderr`.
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

/// What `noos net name` prints on `noos`'s node.
fn net_name(noos: &mut Noos) -> String {
    stdout_of(noos, &["net", "name"])
}

/// The `network` row of `noos net`.
fn network_row(noos: &mut Noos) -> String {
    stdout_of(noos, &["net"])
        .lines()
        .find(|line| line.starts_with("network "))
        .unwrap_or_else(|| panic!("`noos net` has a network row"))
        .to_owned()
}

/// Wait up to 10 seconds for `noos net name` on `noos` to print `expected`.
fn until_prints(noos: &mut Noos, expected: &str) {
    let mut printed = String::new();
    wait_until(&format!("`noos net name` to print {expected:?}"), || {
        printed = net_name(noos);
        printed == expected
    });
}

/// Wait up to 10 seconds for `node` to have `expected` as its network's name.
fn until_known(node: &LocalNode, expected: Option<&str>) {
    wait_until(
        &format!("{} to have the network name {expected:?}", node.id()),
        || node.network_name().as_deref() == expected,
    );
}

/// This node, run by the `noos` binary, in a network with an inviter inside the test.
///
/// Its fields go in the order they stop: this node before its `NOOS_HOME`.
struct Joined {
    run: Noos,
    _home: TempDir,
    inviter: Inviter,
}

impl Joined {
    fn start() -> Self {
        let inviter = Inviter::spawn();
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut run = Noos::in_dir(&home);
        stdout_of(&mut run, &["join", &inviter.invite().to_string()]);

        Self {
            run,
            _home: home,
            inviter,
        }
    }
}

/// A network of two nodes inside the test, named `name`: an inviter, which hands out codes, and a
/// member it invited, which named it.
struct Named {
    inviter: Inviter,
    member: LocalNode,
    _home: TempDir,
}

impl Named {
    fn start(name: &str) -> Self {
        let inviter = Inviter::spawn();
        let home = tempfile::tempdir().expect("a member's NOOS_HOME");
        let member = LocalNode::in_dir_with(&home, |_| ());
        member.join(&inviter);
        member.set_network_name(Some(name));
        until_known(inviter.node(), Some(name));

        Self {
            inviter,
            member,
            _home: home,
        }
    }
}

/// The rows of the `Options:` section of a command's help, as `(flag, description)`, whichever
/// layout clap chose for them.
fn option_rows(help: &str) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = Vec::new();

    for line in help
        .lines()
        .skip_while(|line| *line != "Options:")
        .skip(1)
        .take_while(|line| line.is_empty() || line.starts_with(' '))
    {
        let line = line.trim();
        if line.starts_with('-') {
            let (flag, description) = line.split_once("  ").unwrap_or((line, ""));
            rows.push((flag.to_owned(), description.trim().to_owned()));
        } else if let Some((_, description)) = rows.last_mut()
            && !line.is_empty()
        {
            if !description.is_empty() {
                description.push(' ');
            }
            description.push_str(line);
        }
    }

    rows
}

/// `noos net name`, with or without a name, starts the node when none is running, as `noos name`
/// does, and on a node in no network fails with `this node is not in a network`, exit 1, leaving
/// the node running.
#[test]
fn net_name_in_no_network_starts_the_node_and_says_so() {
    for args in [
        &["net", "name"][..],
        &["net", "name", "reno"],
        &["net", "name", "--clear"],
    ] {
        let mut run = Noos::new();
        assert!(!node_running(run.config()), "no node before the command");

        fails(&mut run, args, 1, NOT_IN_A_NETWORK);
        assert!(
            node_running(run.config()),
            "`noos {}` started the node, and left it running",
            args.join(" ")
        );
    }
}

/// A network has no name until a member sets one: `noos net name` prints nothing.
#[test]
fn a_new_network_has_no_name() {
    let mut nodes = Joined::start();

    assert_eq!(net_name(&mut nodes.run), "");
    assert_eq!(nodes.inviter.node().network_name(), None);
}

/// `noos net name <NAME>` sets the name and prints nothing, after which `noos net name` prints the
/// name and a newline; `noos net name --clear` removes it and prints nothing, after which `noos
/// net name` prints nothing. Clearing a network with no name is no failure.
#[test]
fn net_name_sets_and_clears_the_name() {
    let mut nodes = Joined::start();
    let run = &mut nodes.run;

    assert_eq!(stdout_of(run, &["net", "name", "reno"]), "");
    assert_eq!(net_name(run), "reno\n");

    assert_eq!(stdout_of(run, &["net", "name", "reno-2"]), "");
    assert_eq!(net_name(run), "reno-2\n");

    assert_eq!(stdout_of(run, &["net", "name", "--clear"]), "");
    assert_eq!(net_name(run), "");

    assert_eq!(stdout_of(run, &["net", "name", "--clear"]), "");
    assert_eq!(net_name(run), "");
}

/// The names at the edges of what a name may be are taken.
#[test]
fn names_at_the_limits_are_taken() {
    let mut nodes = Joined::start();

    for name in ["a", "0", "a--b", "abcdefghijklmnopqrstuvwxyz012345"] {
        assert_eq!(stdout_of(&mut nodes.run, &["net", "name", name]), "");
        assert_eq!(net_name(&mut nodes.run), format!("{name}\n"));
    }
}

/// A name that isn't valid fails with what a name takes, exit 2, before a node is started or
/// anything is created, though the node would be in no network.
#[test]
fn a_name_that_is_not_valid_is_a_usage_error() {
    let cases: &[(&[&str], &str)] = &[
        (&["Reno"], "Reno"),
        (&["reno-"], "reno-"),
        (&["--", "-reno"], "-reno"),
        (&["-"], "-"),
        (&[""], ""),
        (&["my_net"], "my_net"),
        (&["reno.noos"], "reno.noos"),
        (&["my net"], "my net"),
        (&["rénö"], "rénö"),
        (&["reno:web"], "reno:web"),
        (
            &["abcdefghijklmnopqrstuvwxyz0123456"],
            "abcdefghijklmnopqrstuvwxyz0123456",
        ),
    ];

    for (tokens, name) in cases {
        let mut run = Noos::new();
        let mut args = vec!["net", "name"];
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

/// A name that isn't valid changes nothing on a node that is running and in a network.
#[test]
fn a_name_that_is_not_valid_changes_nothing() {
    let mut nodes = Joined::start();
    stdout_of(&mut nodes.run, &["net", "name", "reno"]);

    fails(
        &mut nodes.run,
        &["net", "name", "Reno"],
        2,
        &not_valid("Reno"),
    );

    assert_eq!(net_name(&mut nodes.run), "reno\n");
}

/// A name and `--clear` together are clap's usage error, exit 2, in clap's format, before a node
/// is started.
#[test]
fn a_name_with_clear_is_a_usage_error() {
    for args in [
        &["net", "name", "reno", "--clear"][..],
        &["net", "name", "--clear", "reno"],
    ] {
        let mut node = Noos::new();
        let output = run(&mut node, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.starts_with("error: "), "clap's format: {stderr}");
        assert!(stderr.contains("cannot be used with"), "{stderr}");
        assert!(
            stderr.contains("Usage: noos net name [OPTIONS] [NAME]"),
            "{stderr}"
        );
        assert_eq!(output.stdout, b"");
        assert!(!node_running(node.config()), "{args:?} started a node");
    }
}

/// A name set or cleared with `noos net name` reaches a member within 10 seconds, and a name a
/// member sets or clears reaches `noos net name` within 10 seconds: any member may change it.
#[test]
fn members_learn_the_name_and_its_changes_within_10_seconds() {
    let mut nodes = Joined::start();
    let member = nodes.inviter.node();

    stdout_of(&mut nodes.run, &["net", "name", "reno"]);
    until_known(member, Some("reno"));

    member.set_network_name(Some("home"));
    until_prints(&mut nodes.run, "home\n");

    stdout_of(&mut nodes.run, &["net", "name", "--clear"]);
    until_known(member, None);

    member.set_network_name(Some("basalt"));
    until_prints(&mut nodes.run, "basalt\n");

    member.set_network_name(None);
    until_prints(&mut nodes.run, "");
}

/// A node that joins a network with a name learns it within 10 seconds.
#[test]
fn a_node_that_joins_learns_the_name() {
    let named = Named::start("reno");
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&home);
    stdout_of(&mut run, &["join", &named.inviter.invite().to_string()]);

    until_prints(&mut run, "reno\n");
}

/// `noos net` ends its `network` row with two spaces and the network's name, or `-` when it has
/// none; the other rows are as they were.
#[test]
fn net_ends_the_network_row_with_the_name() {
    let mut nodes = Joined::start();
    let id = network(nodes.run.config())
        .network
        .expect("the join put this node in a network");
    let this = node_id(nodes.run.config());

    let before = stdout_of(&mut nodes.run, &["net"]);
    let lines: Vec<&str> = before.lines().collect();
    assert_eq!(lines.len(), 3, "{before}");
    assert_eq!(lines[0], format!("network  {id}  -"), "{before}");
    assert!(
        lines[1].starts_with(&format!("self     {this}  ")),
        "{before}"
    );
    assert!(
        lines[2].starts_with(&format!("member   {}  ", nodes.inviter.id())),
        "{before}"
    );

    stdout_of(&mut nodes.run, &["net", "name", "reno"]);
    assert_eq!(network_row(&mut nodes.run), format!("network  {id}  reno"));

    // The inviter renames it after it learned "reno", so its rename supersedes it whatever the
    // two clocks read.
    until_known(nodes.inviter.node(), Some("reno"));
    nodes.inviter.node().set_network_name(Some("home"));
    let expected = format!("network  {id}  home");
    wait_until("`noos net` to show the member's name", || {
        network_row(&mut nodes.run) == expected
    });

    nodes.inviter.node().set_network_name(None);
    let expected = format!("network  {id}  -");
    wait_until("`noos net` to show the name was cleared", || {
        network_row(&mut nodes.run) == expected
    });
}

/// The name is kept across restarts, with no member there to give it back, and so is a clear.
#[test]
fn the_name_is_kept_across_restarts() {
    let mut nodes = Joined::start();
    stdout_of(&mut nodes.run, &["net", "name", "reno"]);
    until_known(nodes.inviter.node(), Some("reno"));
    let Joined {
        mut run,
        _home,
        inviter,
    } = nodes;
    drop(inviter);

    stdout_of(&mut run, &["stop"]);
    assert_eq!(net_name(&mut run), "reno\n", "the name, after a restart");

    stdout_of(&mut run, &["net", "name", "--clear"]);
    stdout_of(&mut run, &["stop"]);
    assert_eq!(net_name(&mut run), "", "the clear, after a restart");
}

/// `noos leave` forgets the name, across a restart too, and a node that then joins a network with
/// no name has none, shows `-` in `noos net`, and gives the name it had to nobody.
#[test]
fn leave_forgets_the_name() {
    let mut nodes = Joined::start();
    stdout_of(&mut nodes.run, &["net", "name", "reno"]);
    until_known(nodes.inviter.node(), Some("reno"));

    stdout_of(&mut nodes.run, &["leave"]);
    fails(&mut nodes.run, &["net", "name"], 1, NOT_IN_A_NETWORK);
    assert_eq!(stdout_of(&mut nodes.run, &["net"]), "not in a network\n");

    stdout_of(&mut nodes.run, &["stop"]);
    fails(&mut nodes.run, &["net", "name"], 1, NOT_IN_A_NETWORK);

    let other = Inviter::spawn();
    stdout_of(&mut nodes.run, &["join", &other.invite().to_string()]);
    let id = network(nodes.run.config())
        .network
        .expect("the join put this node in a network");
    thread::sleep(QUIET);

    assert_eq!(net_name(&mut nodes.run), "", "the new network has no name");
    assert_eq!(network_row(&mut nodes.run), format!("network  {id}  -"));
    assert_eq!(
        other.node().network_name(),
        None,
        "this node gave the new network no name"
    );
    assert_eq!(
        nodes.inviter.node().network_name().as_deref(),
        Some("reno"),
        "the network it left keeps its name"
    );
}

/// A node that leaves and joins another network takes that network's name.
#[test]
fn a_node_that_joins_another_network_takes_its_name() {
    let mut nodes = Joined::start();
    stdout_of(&mut nodes.run, &["net", "name", "reno"]);
    until_known(nodes.inviter.node(), Some("reno"));
    let named = Named::start("home");

    stdout_of(&mut nodes.run, &["leave"]);
    stdout_of(
        &mut nodes.run,
        &["join", &named.inviter.invite().to_string()],
    );

    until_prints(&mut nodes.run, "home\n");
    thread::sleep(QUIET);
    assert_eq!(net_name(&mut nodes.run), "home\n");
    assert_eq!(named.inviter.node().network_name().as_deref(), Some("home"));
    assert_eq!(named.member.network_name().as_deref(), Some("home"));
}

/// `noos net --help` lists `name` with its one line, and `noos net name --help` says what it does,
/// what it takes, and its usage.
#[test]
fn help_lists_and_describes_net_name() {
    let mut run = Noos::new();
    let help = stdout_of(&mut run, &["net", "--help"]);
    assert!(
        help.lines()
            .any(|line| line == "  name  Show or set this network's name"),
        "`noos net --help` lists `name`:\n{help}"
    );
    assert!(
        help.lines().any(|line| line == "Usage: noos net [COMMAND]"),
        "{help}"
    );

    let help = stdout_of(&mut run, &["net", "name", "--help"]);
    assert!(
        help.starts_with("Show or set this network's name.\n"),
        "{help}"
    );
    assert!(
        help.contains(
            "With no name, prints this network's name, or nothing when it has none. Any member \
             may set or clear it, and every member learns it."
        ),
        "{help}"
    );
    assert!(
        help.lines()
            .any(|line| line == "Usage: noos net name [OPTIONS] [NAME]"),
        "{help}"
    );
    assert_eq!(
        help_section(&help, "Arguments:"),
        [(
            "[NAME]".to_owned(),
            "Name to give this network: 1 to 32 lowercase letters, digits and -".to_owned()
        )],
        "{help}"
    );
    assert_eq!(
        option_rows(&help),
        [
            (
                "--clear".to_owned(),
                "Remove this network's name".to_owned()
            ),
            (
                "-h, --help".to_owned(),
                "Print help (see a summary with '-h')".to_owned()
            ),
        ],
        "{help}"
    );
    assert!(!node_running(run.config()), "help started a node");
}

/// A member on the previous release, 0.1.40, which has no network names, still joins a named
/// network with a code `noos invite` printed, is listed by `noos net`, and pings and is pinged;
/// the name still reaches the members on this release.
#[test]
fn a_member_on_the_previous_release_still_joins_lists_and_pings() {
    let mut nodes = Joined::start();
    stdout_of(&mut nodes.run, &["net", "name", "reno"]);
    let this = node_id(nodes.run.config());

    let home = tempfile::tempdir().expect("the old member's NOOS_HOME");
    let old = LocalNode::in_dir_with(&home, |config| {
        config.withhold(noos_node::Shared::NetworkName);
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
    wait_until("the old member to list this node", || {
        listed(&network(old.config())).contains(&this)
    });
    wait_until("this node to list the old member", || {
        listed(&network(nodes.run.config())).contains(&old.id())
    });

    nodes.inviter.node().set_network_name(Some("home"));
    until_prints(&mut nodes.run, "home\n");

    let net = stdout_of(&mut nodes.run, &["net"]);
    assert!(
        net.lines()
            .any(|line| line.starts_with(&format!("member   {}  ", old.id()))),
        "{net}"
    );
    let line = stdout_of(&mut nodes.run, &["ping", &old.id().to_string()]);
    assert!(line.ends_with(" ms, direct, post-quantum\n"), "{line:?}");
    old.block_on(async {
        let mut client = noos_node::Client::connect(old.config())
            .await
            .expect("connect to the old member");
        client
            .ping(this)
            .await
            .expect("the old member pings this node");
    });
}
