use noos_node::{ENV_TEST_HOSTNAME, NodeId};
use tempfile::TempDir;

use crate::common::{Inviter, Noos, network, node_id, noos, wait_until};

struct Trio {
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
            first,
            second,
            inviter,
        }
    }
}

fn joiner_dirs() -> [TempDir; 2] {
    [
        tempfile::tempdir().expect("temp NOOS_HOME for the first joiner"),
        tempfile::tempdir().expect("temp NOOS_HOME for the second joiner"),
    ]
}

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

fn members(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter(|line| line.starts_with("member"))
        .map(|line| {
            let mut columns = line.split_whitespace();
            let _label = columns.next().expect("a member row has a label");
            let node = columns.next().expect("a member row names a node id");
            let link = columns.next().expect("a member row names a link");

            (node.to_owned(), link.to_owned())
        })
        .collect()
}

fn link_to(rows: &[(String, String)], node: NodeId) -> String {
    let node = node.to_string();

    rows.iter().find(|(listed, _)| *listed == node).map_or_else(
        || panic!("`noos net` does not list {node}: {rows:?}"),
        |(_, link)| link.clone(),
    )
}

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

#[test]
fn a_node_with_no_network_says_so() {
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");

    let mut run = Noos::in_dir(&dir);
    run.arg("invite").assert().success();

    run.reset_args()
        .arg("net")
        .assert()
        .success()
        .stderr("")
        .stdout("not in a network\n");
}

#[test]
fn net_without_a_node_says_the_node_is_not_running() {
    let mut run = noos();

    run.arg("net")
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: the node is not running\n");
}

#[test]
fn every_row_starts_its_values_in_the_same_column() {
    let dirs = joiner_dirs();
    let mut trio = Trio::assembled(&dirs);

    let output = net(&mut trio.first);
    let columns = value_columns(&output);

    assert_eq!(columns.len(), 4, "{output}");
    assert!(
        columns.windows(2).all(|pair| pair[0] == pair[1]),
        "`noos net` pads its labels per label rather than to one column: {output}"
    );
    assert_eq!(
        columns[0],
        "network".len() + 2,
        "every row starts its values in the column after the longest label: {output}",
    );
}
