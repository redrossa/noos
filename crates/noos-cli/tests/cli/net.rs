//! `noos net`, end to end: the rows a node's network prints as, and the two cases where there is
//! nothing to print.
//!
//! `noos net` reports a node that is already there. It starts nothing and dials nobody, so the rows
//! it prints are what that node holds: which network it is in, its own ID, and every member it
//! lists with the link it currently holds to that member — `-` when it holds none. A join enrolls a
//! member without dialling it, and an announcement is a dial, which is what the two three-node
//! tests are for.

use noos_node::{ENV_TEST_HOSTNAME, NodeId};
use tempfile::TempDir;

use crate::common::{Inviter, Noos, network, node_id, noos, wait_until};

/// Three nodes in one network: `inviter` invited `first`, then invited `second`, so the second join
/// was announced to the first.
///
/// Each joiner is the real binary in a `NOOS_HOME` of its own, which is what makes its `noos net` the
/// thing under test. The directories belong to the test, because dropping a [`Noos`] stops the node
/// in it and that has to happen before a directory goes away.
struct Trio {
    /// In this order, so the two nodes started by a join stop before the inviter's own node does.
    first: Noos,
    second: Noos,
    inviter: Inviter,
}

impl Trio {
    fn assembled(dirs: &[TempDir; 2]) -> Self {
        let inviter = Inviter::spawn();

        let mut first = Noos::in_dir(&dirs[0]);
        first
            .args(["join", &inviter.invite().to_string()])
            .assert()
            .success();

        let mut second = Noos::in_dir(&dirs[1]);
        second
            .args(["join", &inviter.invite().to_string()])
            .assert()
            .success();

        Self {
            inviter,
            first,
            second,
        }
    }
}

/// The two data directories a [`Trio`] needs.
fn joiner_dirs() -> [TempDir; 2] {
    [
        tempfile::tempdir().expect("temp NOOS_HOME for the first joiner"),
        tempfile::tempdir().expect("temp NOOS_HOME for the second joiner"),
    ]
}

/// What `noos net` prints for the node in `run`'s directory.
///
/// It has to succeed here: what it prints is the thing under test, and the cases where it fails are
/// tests of their own.
fn net(run: &mut Noos) -> String {
    let output = run
        .reset_args()
        .arg("net")
        .output()
        .expect("run the noos binary");

    assert!(
        output.status.success(),
        "`noos net` failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        output.stderr.is_empty(),
        "`noos net` said something on stderr: {}",
        String::from_utf8_lossy(&output.stderr),
    );

    String::from_utf8(output.stdout).expect("`noos net` should print UTF-8")
}

/// The `member` rows of `noos net`, as `(node id, what the link column says)`, leaving out the name
/// each row ends with.
fn members(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter(|line| line.starts_with("member"))
        .map(|line| {
            let mut columns = line.split_whitespace();
            // Past the label: a member row is a node ID and then its link.
            let _label = columns.next().expect("a member row has a label");
            let node = columns.next().expect("a member row names a node id");
            let link = columns.next().expect("a member row names a link");

            (node.to_owned(), link.to_owned())
        })
        .collect()
}

/// What `noos net` says about the link to `node`, out of the rows `members` read.
fn link_to(rows: &[(String, String)], node: NodeId) -> String {
    let node = node.to_string();

    rows.iter()
        .find(|(listed, _)| *listed == node)
        .map(|(_, link)| link.clone())
        .unwrap_or_else(|| panic!("`noos net` does not list {node}: {rows:?}"))
}

/// The column each row starts its values in, however long its label is.
fn value_columns(output: &str) -> Vec<usize> {
    output
        .lines()
        .map(|line| {
            let label = line.split_whitespace().next().unwrap_or_default();

            label.len()
                + line[label.len()..]
                    .find(|c: char| !c.is_whitespace())
                    .expect("a row has a value")
        })
        .collect()
}

/// A node's own network, as three rows: which network, which node, and who is in it with it. The
/// `network` row ends with two spaces and the network's name, `-` for a network with none, as a
/// new one is, and the `self` row and each `member` row with two spaces and that node's name.
///
/// A join is how a node comes to have a member, and the join itself happens on the join protocol,
/// which is over once both sides hold a member list. Neither side dialled the other on the member
/// protocol, so the member prints `-` for its link. The names arrive within 10 seconds of the join.
#[test]
fn a_network_prints_its_id_its_node_and_its_members() {
    let inviter = Inviter::spawn_with(|config| config.test_hostname = Some("Desktop".to_owned()));
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut run = Noos::in_dir(&dir);
    run.env(ENV_TEST_HOSTNAME, "laptop");
    run.args(["join", &inviter.invite().to_string()])
        .assert()
        .success();

    let network_id = network(run.config())
        .network
        .expect("the join put this node in a network");

    let expected = format!(
        "network  {network_id}  -\n\
         self     {}  laptop\n\
         member   {}  -  desktop\n",
        node_id(run.config()),
        inviter.id(),
    );
    let mut printed = String::new();
    wait_until("`noos net` to print both names", || {
        printed = net(&mut run);
        printed == expected
    });
    assert_eq!(printed, expected);
}

/// Members print in ID order, whatever order the joins happened in, and a node is never in its own
/// list.
#[test]
fn members_print_sorted_by_id() {
    let dirs = joiner_dirs();
    let mut trio = Trio::assembled(&dirs);

    let expected: Vec<NodeId> = {
        let mut ids = vec![trio.inviter.id(), node_id(trio.second.config())];
        ids.sort();
        ids
    };

    let output = net(&mut trio.first);
    let printed: Vec<String> = members(&output)
        .iter()
        .map(|(node, _)| node.clone())
        .collect();

    assert_eq!(
        printed,
        expected.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "`noos net` lists members in ID order: {output}"
    );
}

/// A member that dialled this node prints the route that dial travels on, because a route is what a
/// connection reports and this node holds that connection: the inviter announcing a join dials the
/// members it already had.
///
/// The member that was announced — listed because it was named, never dialled — prints `-`. That is
/// the ordinary state of a network: a member list is not a set of connections.
#[test]
fn a_member_that_dialled_this_node_prints_its_route() {
    let dirs = joiner_dirs();
    let mut trio = Trio::assembled(&dirs);

    let announced = node_id(trio.second.config());
    let rows = members(&net(&mut trio.first));

    assert_eq!(
        link_to(&rows, trio.inviter.id()),
        "direct",
        "the member that dialled this node to announce the other join: {rows:?}"
    );
    assert_eq!(
        link_to(&rows, announced),
        "-",
        "the member this node was only told about: {rows:?}"
    );
    assert_eq!(rows.len(), 2, "{rows:?}");
}

/// A member prints a route once this node has dialled it, and `-` before that.
///
/// The ping is what makes the difference, and it is the only thing that can be: the answer arrives
/// on a connection this node keeps, and `noos net` reports the connections it holds without dialling
/// anybody to find out.
#[test]
fn a_member_a_ping_reached_prints_the_route_that_ping_travelled_on() {
    let inviter = Inviter::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut run = Noos::in_dir(&dir);
    run.args(["join", &inviter.invite().to_string()])
        .assert()
        .success();

    let member = inviter.id().to_string();
    let before = members(&net(&mut run));
    assert_eq!(
        link_to(&before, inviter.id()),
        "-",
        "nothing has dialled this member yet: {before:?}"
    );

    run.reset_args().args(["ping", &member]).assert().success();

    let after = members(&net(&mut run));
    assert_eq!(
        link_to(&after, inviter.id()),
        "direct",
        "the ping travelled on a connection this node still holds: {after:?}"
    );
}

/// A node that is running but in no network says so, and exits successfully: having no network is a
/// state, not a failure.
#[test]
fn a_node_with_no_network_says_so() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    // A command that does start a node, so this one has a node to report on.
    let mut run = Noos::in_dir(&dir);
    run.arg("invite").assert().success();

    run.reset_args()
        .arg("net")
        .assert()
        .success()
        .stderr("")
        .stdout("not in a network\n");
}

/// `noos net` without a node is the node not running: exit 1, the reason on stderr, and nothing on
/// stdout. `autostart.rs` is where the other half — that it did not start one either — is checked.
#[test]
fn net_without_a_node_says_the_node_is_not_running() {
    let mut run = noos();

    run.arg("net")
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: the node is not running\n");
}

/// Every row puts its values in the same column, however long its label is: the columns are what
/// makes `noos net` readable in a terminal rather than a wall of text.
#[test]
fn every_row_starts_its_values_in_the_same_column() {
    let dirs = joiner_dirs();
    let mut trio = Trio::assembled(&dirs);

    let output = net(&mut trio.first);
    let columns = value_columns(&output);

    // One network row, one self row, and one member row per member.
    assert_eq!(columns.len(), 4, "{output}");
    assert!(
        columns.windows(2).all(|pair| pair[0] == pair[1]),
        "`noos net` pads its labels per label rather than to one column: {output}"
    );
    assert_eq!(
        columns[0],
        // The column is the longest label, `network`, plus the two spaces after it.
        "network".len() + 2,
        "every row starts its values in the column after the longest label: {output}",
    );
}
