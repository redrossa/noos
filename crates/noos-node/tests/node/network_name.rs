//! The network's name: what it may be, who may set or clear it, how every member learns it, which
//! change wins when members change it apart, and what restarting, leaving and joining do to it.
//!
//! A member that has to be reached again by members that did not see it restart is started on a
//! port of its own ([`Config::bind_port`]), so it comes back on the address they hold for it. A
//! node with [`Config::share_network_name`] off stands in for a node on noos 0.1.40, which has no
//! network names.
//!
//! [`Config::bind_port`]: noos_node::Config::bind_port
//! [`Config::share_network_name`]: noos_node::Config::share_network_name

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use noos_node::{Client, Config, Error, NetworkName, NodeId};

use crate::common::{
    SETTLE_TIMEOUT, TRIO_ANNOUNCE_LIMIT, TestNode, bounded, issue, spawn_changing_config,
};

/// How long a test watches a node to see that a name does *not* reach it: past the time a name
/// takes to travel between two members that reach each other.
const QUIET: Duration = Duration::from_secs(3);

/// What a node says a name that isn't valid is.
fn not_valid(input: &str) -> String {
    format!(
        "'{input}' is not a valid name; it takes 1 to 32 lowercase letters, digits and -, not \
         starting or ending with -"
    )
}

fn name(text: &str) -> NetworkName {
    text.parse().expect("a valid network name")
}

/// A port nothing is bound on right now, for a member that has to come back on the same address.
fn free_port() -> u16 {
    std::net::UdpSocket::bind(("0.0.0.0", 0))
        .and_then(|socket| socket.local_addr())
        .expect("bind a UDP socket to find a free port")
        .port()
}

/// How a node in these tests is started.
#[derive(Debug, Clone, Copy)]
struct Kind {
    /// On a port of its own, so it can stop and start again where its members dial it.
    fixed_port: bool,
    /// Standing in for a node on noos 0.1.40: no network names.
    old: bool,
}

const NEW: Kind = Kind {
    fixed_port: false,
    old: false,
};
const FIXED: Kind = Kind {
    fixed_port: true,
    old: false,
};
const OLD: Kind = Kind {
    fixed_port: false,
    old: true,
};

/// A node of `kind`, which waits [`TRIO_ANNOUNCE_LIMIT`] for a member it tells something.
async fn spawn(kind: Kind) -> TestNode {
    spawn_changing_config(|config: &mut Config| {
        config.announce_timeout = TRIO_ANNOUNCE_LIMIT;
        if kind.fixed_port {
            config.bind_port = Some(free_port());
        }
        if kind.old {
            config.share_network_name = false;
        }
    })
    .await
}

/// `joiner` joins `inviter`'s network with a code `inviter` issued.
async fn join(joiner: &TestNode, inviter: &TestNode) {
    let invite = issue(inviter).await;
    joiner
        .client()
        .await
        .join(&invite)
        .await
        .expect("join the inviter's network");
}

/// One node per kind, the first inviting every other one, in order.
async fn network_of(kinds: &[Kind]) -> Vec<TestNode> {
    let mut nodes = Vec::new();
    for kind in kinds {
        nodes.push(spawn(*kind).await);
    }
    for joiner in &nodes[1..] {
        join(joiner, &nodes[0]).await;
    }
    nodes
}

/// `node`'s network's name, as `noos net name` asks for it.
async fn name_of(node: &TestNode) -> Option<String> {
    node.client()
        .await
        .network_name()
        .await
        .expect("the node says its network's name")
        .map(|name| name.as_str().to_owned())
}

/// Give `node`'s network the name `text`, or clear it, as `noos net name` asks.
async fn set(node: &TestNode, text: Option<&str>) {
    let name = text.map(name);
    node.client()
        .await
        .set_network_name(name.as_ref())
        .await
        .expect("the node takes its network's name");
}

/// Ask `node` for its network's name until it is `expected`, for up to [`SETTLE_TIMEOUT`], 10
/// seconds, the time a member has to learn it.
async fn until_named(node: &TestNode, what: &str, expected: Option<&str>) {
    until_named_by(node, what, expected, Instant::now() + SETTLE_TIMEOUT).await;
}

/// Ask `node` for its network's name until it is `expected`, which it has to be by `deadline`: a
/// read that finds it after the deadline fails too.
async fn until_named_by(node: &TestNode, what: &str, expected: Option<&str>, deadline: Instant) {
    let mut client = node.client().await;
    loop {
        let known = client
            .network_name()
            .await
            .expect("the node says its network's name")
            .map(|name| name.as_str().to_owned());
        let late = Instant::now() > deadline;
        if known.as_deref() == expected {
            assert!(
                !late,
                "{what}: the node learned {expected:?} past the deadline"
            );
            return;
        }
        assert!(
            !late,
            "{what}: by the deadline the node has {known:?}, not {expected:?}",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `node` has no network, so asking for its network's name fails.
async fn expect_not_in_network(client: &mut Client) {
    match client.network_name().await {
        Err(Error::NotInNetwork) => {}
        other => panic!("expected NotInNetwork, got {other:?}"),
    }
}

/// A network name is 1 to 32 lowercase ASCII letters, digits and `-`, not starting or ending with
/// `-`, as a node name is, and it reads back as it was given.
#[test]
fn a_network_name_is_1_to_32_lowercase_letters_digits_and_dashes() {
    for text in [
        "a",
        "0",
        "reno",
        "reno-2",
        "a-b-c",
        "a--b",
        "123",
        // 32 characters, the most a name may have.
        "abcdefghijklmnopqrstuvwxyz012345",
    ] {
        let parsed: NetworkName = text
            .parse()
            .unwrap_or_else(|err| panic!("{text:?} is a valid name: {err}"));
        assert_eq!(parsed.as_str(), text);
        assert_eq!(parsed.to_string(), text);
    }
    assert_eq!(NetworkName::MAX_LEN, 32);
}

/// Anything else is not a network name, and the error says what a name takes, in the words a node
/// name's error has.
#[test]
fn anything_else_is_not_a_valid_network_name() {
    for text in [
        "",
        // 33 characters.
        "abcdefghijklmnopqrstuvwxyz0123456",
        "-reno",
        "reno-",
        "-",
        "--",
        "Reno",
        "RENO",
        "reno_2",
        "reno.noos",
        "re no",
        " reno",
        "reno\n",
        "rénö",
        "reno:web",
    ] {
        let err = text
            .parse::<NetworkName>()
            .expect_err(&format!("{text:?} is not a valid name"));
        assert!(
            matches!(&err, Error::InvalidNetworkName { input } if input == text),
            "{err:?}"
        );
        assert_eq!(err.to_string(), not_valid(text));
    }
}

/// A node in no network has no network to name: asking for, setting and clearing its name all
/// fail, and a node that then joins a network finds no name there.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_in_no_network_has_no_network_name() {
    bounded(async {
        let a = spawn(NEW).await;
        let mut client = a.client().await;

        expect_not_in_network(&mut client).await;
        for asked in [Some(name("reno")), None] {
            match client.set_network_name(asked.as_ref()).await {
                Err(Error::NotInNetwork) => {}
                other => panic!("setting {asked:?}: expected NotInNetwork, got {other:?}"),
            }
        }
        expect_not_in_network(&mut client).await;

        let b = spawn(NEW).await;
        join(&b, &a).await;
        assert_eq!(name_of(&a).await, None, "the setting changed nothing");
    })
    .await
}

/// A network has no name until a member sets one: neither the inviter nor the node that joined has
/// one, even after the time a name takes to travel.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_network_has_no_name() {
    bounded(async {
        let nodes = network_of(&[NEW, NEW]).await;
        tokio::time::sleep(QUIET).await;

        for node in &nodes {
            assert_eq!(name_of(node).await, None);
        }
    })
    .await
}

/// The member that sets or clears the name has it at once, and every other member learns it, and
/// each change to it, within 10 seconds of the change: one deadline for all of them. Any member may make a change: the inviter, the node it
/// invited, and a member neither of them invited the other.
#[tokio::test(flavor = "multi_thread")]
async fn any_member_sets_or_clears_the_name_and_every_member_learns_it() {
    bounded(async {
        let nodes = network_of(&[NEW, NEW, NEW]).await;
        let [a, b, c] = nodes.as_slice() else {
            unreachable!("three nodes")
        };

        let steps: [(&TestNode, &str, Option<&str>); 5] = [
            (a, "the inviter sets it", Some("reno")),
            (b, "a member renames it", Some("basalt")),
            (c, "another member clears it", None),
            (c, "the same member sets it again", Some("home")),
            (a, "the inviter clears it", None),
        ];
        for (by, what, expected) in steps {
            let deadline = Instant::now() + SETTLE_TIMEOUT;
            set(by, expected).await;
            assert_eq!(name_of(by).await.as_deref(), expected, "{what}, at once");
            for node in [a, b, c] {
                until_named_by(node, what, expected, deadline).await;
            }
        }
    })
    .await
}

/// Clearing a network that has no name is no failure, and leaves it with none.
#[tokio::test(flavor = "multi_thread")]
async fn clearing_a_network_with_no_name_is_no_failure() {
    bounded(async {
        let nodes = network_of(&[NEW, NEW]).await;

        set(&nodes[1], None).await;
        assert_eq!(name_of(&nodes[1]).await, None);
        tokio::time::sleep(QUIET).await;
        assert_eq!(name_of(&nodes[0]).await, None);
    })
    .await
}

/// A node that joins a network that has a name learns it within 10 seconds, from the member it
/// joined through.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_joins_learns_the_name() {
    bounded(async {
        let a = spawn(NEW).await;
        let b = spawn(NEW).await;
        join(&b, &a).await;
        set(&a, Some("reno")).await;
        until_named(&b, "B learns the name", Some("reno")).await;

        let c = spawn(NEW).await;
        join(&c, &b).await;
        until_named(&c, "C, which joined through B, learns it", Some("reno")).await;
    })
    .await
}

/// A member that was offline while the name changed learns it when it next reaches a member that
/// has it, though that is not the member that made the change: C is offline while A names the
/// network, and A is offline when C comes back and reaches B.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_was_offline_learns_the_name_from_any_member_that_has_it() {
    bounded(async {
        let mut nodes = network_of(&[NEW, NEW, NEW]).await;
        let c = nodes.pop().expect("C");
        let b = nodes.pop().expect("B");
        let a = nodes.pop().expect("A");

        let c_offline = c.stop().await;
        set(&a, Some("reno")).await;
        until_named(&b, "B learns the name from A", Some("reno")).await;
        let _a_offline = a.stop().await;

        let c = c_offline.start().await;
        until_named(&c, "C learns the name from B", Some("reno")).await;
    })
    .await
}

/// The two nodes of `nodes`, the one with the greater node ID first.
fn greater_first(mut nodes: Vec<TestNode>) -> (TestNode, TestNode) {
    let second = nodes.pop().expect("two nodes");
    let first = nodes.pop().expect("two nodes");
    if first.id() > second.id() {
        (first, second)
    } else {
        (second, first)
    }
}

/// Two members that can't reach each other each set the name, one after the other: once they
/// reach each other, both have the name set last. The member that set it first has the greater
/// node ID, so it is the order of the changes that decides, not the IDs.
#[tokio::test(flavor = "multi_thread")]
async fn of_names_set_apart_every_member_ends_with_the_one_set_last() {
    bounded(async {
        let (early, late) = greater_first(network_of(&[FIXED, FIXED]).await);

        let late_offline = late.stop().await;
        set(&early, Some("early")).await;
        let early_offline = early.stop().await;

        let late = late_offline.start_on_its_port().await;
        set(&late, Some("late")).await;
        let early = early_offline.start_on_its_port().await;

        until_named(&early, "the member that set it first", Some("late")).await;
        until_named(&late, "the member that set it last", Some("late")).await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(name_of(&early).await.as_deref(), Some("late"));
        assert_eq!(name_of(&late).await.as_deref(), Some("late"));
    })
    .await
}

/// A clear is a change like any other: a member that clears the name after another member, which
/// it can't reach, renamed the network, leaves every member with no name.
#[tokio::test(flavor = "multi_thread")]
async fn a_clear_made_last_wins_over_a_name_set_apart_before_it() {
    bounded(async {
        let (early, late) = greater_first(network_of(&[FIXED, FIXED]).await);
        set(&late, Some("reno")).await;
        until_named(&early, "both have the first name", Some("reno")).await;

        let late_offline = late.stop().await;
        set(&early, Some("early")).await;
        let early_offline = early.stop().await;

        let late = late_offline.start_on_its_port().await;
        set(&late, None).await;
        let early = early_offline.start_on_its_port().await;

        until_named(&early, "the member that renamed it first", None).await;
        until_named(&late, "the member that cleared it last", None).await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(name_of(&early).await, None);
        assert_eq!(name_of(&late).await, None);
    })
    .await
}

/// The name is kept across restarts, with no member there to give it back, and so is a clear.
#[tokio::test(flavor = "multi_thread")]
async fn the_name_is_kept_across_restarts() {
    bounded(async {
        let mut nodes = network_of(&[NEW, NEW]).await;
        let b = nodes.pop().expect("B");
        let a = nodes.pop().expect("A");
        set(&a, Some("reno")).await;
        until_named(&b, "B learns the name", Some("reno")).await;

        let b_offline = b.stop().await;
        let a = a.restart().await;
        assert_eq!(name_of(&a).await.as_deref(), Some("reno"), "A kept it");

        let a_offline = a.stop().await;
        let b = b_offline.start().await;
        assert_eq!(name_of(&b).await.as_deref(), Some("reno"), "B kept it");

        set(&b, None).await;
        let b = b.restart().await;
        assert_eq!(name_of(&b).await, None, "B kept the clear");
        drop(a_offline);
    })
    .await
}

/// Leaving forgets the name, across a restart too, and a node that then joins a network with no
/// name has none, and gives the one it had to nobody.
#[tokio::test(flavor = "multi_thread")]
async fn leaving_forgets_the_name() {
    bounded(async {
        let nodes = network_of(&[NEW, NEW]).await;
        let [a, b] = nodes.as_slice() else {
            unreachable!("two nodes")
        };
        set(a, Some("reno")).await;
        until_named(b, "B learns the name", Some("reno")).await;

        let mut on_b = b.client().await;
        on_b.leave().await.expect("B leaves");
        expect_not_in_network(&mut on_b).await;
        drop(on_b);

        let mut nodes = nodes;
        let b = nodes.pop().expect("B").restart().await;
        expect_not_in_network(&mut b.client().await).await;

        let other = spawn(NEW).await;
        join(&b, &other).await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(name_of(&b).await, None, "the network B joined has no name");
        assert_eq!(name_of(&other).await, None, "and B didn't give it one");
        assert_eq!(
            name_of(&nodes[0]).await.as_deref(),
            Some("reno"),
            "the network B left keeps its name"
        );
    })
    .await
}

/// The members `node` lists.
async fn members_of(node: &TestNode) -> Vec<NodeId> {
    node.client()
        .await
        .network()
        .await
        .expect("the node lists its network")
        .members
        .iter()
        .map(|member| member.node)
        .collect()
}

/// The entries of `config`'s data folder that belong to the network or its name, but `folder`, by
/// name, with what the name's file holds. Not the record's: members may sync it meanwhile.
fn network_files(config: &Config, folder: &std::path::Path) -> Vec<(String, Option<Vec<u8>>)> {
    let name_file = config.network_name_path();
    let mut files: Vec<(String, Option<Vec<u8>>)> = std::fs::read_dir(&config.data_dir)
        .expect("list the data folder")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path != folder)
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("network"))
        })
        .map(|path| {
            let held = (path == name_file).then(|| std::fs::read(&path).expect("read the name"));
            (path.display().to_string(), held)
        })
        .collect();
    files.sort();
    files
}

/// B leaves while a folder stands where the leave has to write the file `in_the_way` gives for
/// B's config, so the leave can't finish: it fails, saying how to recover, and changes nothing.
/// B is still in its network with its name, across a restart too, and A, which B didn't tell,
/// still lists it. With the folder gone, B leaves.
async fn a_leave_that_cannot_write_changes_nothing(in_the_way: impl Fn(&Config) -> PathBuf) {
    let mut nodes = network_of(&[NEW, NEW]).await;
    let b = nodes.pop().expect("B");
    let a = nodes.pop().expect("A");
    set(&a, Some("reno")).await;
    until_named(&b, "B learns the name", Some("reno")).await;

    let folder = in_the_way(&b.config);
    std::fs::create_dir_all(folder.join("in-the-way")).expect("a folder in the way");
    let before = network_files(&b.config, &folder);
    let failed = b.client().await.leave().await.expect_err("the leave fails");
    assert_eq!(
        network_files(&b.config, &folder),
        before,
        "no file of the network or its name made, moved or changed"
    );
    assert!(
        failed.to_string().contains("run `noos leave` again"),
        "says how to recover: {failed}"
    );
    assert_eq!(
        name_of(&b).await.as_deref(),
        Some("reno"),
        "B keeps the name"
    );
    assert_eq!(
        members_of(&b).await,
        vec![a.id()],
        "B is still in the network"
    );
    tokio::time::sleep(QUIET).await;
    assert!(members_of(&a).await.contains(&b.id()), "A wasn't told");

    std::fs::remove_dir_all(&folder).expect("clear the way");
    let b = b.restart().await;
    assert_eq!(
        name_of(&b).await.as_deref(),
        Some("reno"),
        "kept across a restart"
    );
    assert_eq!(
        members_of(&b).await,
        vec![a.id()],
        "in the network across a restart"
    );

    let mut on_b = b.client().await;
    on_b.leave().await.expect("B leaves");
    expect_not_in_network(&mut on_b).await;
}

/// A leave that can't move the saved name out of the way, as when another process holds the file
/// open, changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_leave_that_cannot_forget_the_name_changes_nothing() {
    bounded(a_leave_that_cannot_write_changes_nothing(|config| {
        config.network_name_path().with_extension("json.leaving")
    }))
    .await
}

/// A leave that can't save the network record without the network changes nothing: not the name
/// either.
#[tokio::test(flavor = "multi_thread")]
async fn a_leave_that_cannot_save_the_record_changes_nothing() {
    bounded(a_leave_that_cannot_write_changes_nothing(|config| {
        config.network_path().with_extension("json.tmp")
    }))
    .await
}

/// A node that leaves a network with a name and joins another network that has one takes that
/// network's name.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_joins_another_network_takes_its_name() {
    bounded(async {
        let nodes = network_of(&[NEW, NEW]).await;
        let [a, b] = nodes.as_slice() else {
            unreachable!("two nodes")
        };
        set(a, Some("reno")).await;
        until_named(b, "B learns the name", Some("reno")).await;

        let others = network_of(&[NEW, NEW]).await;
        set(&others[0], Some("home")).await;
        until_named(&others[1], "the other network is named", Some("home")).await;

        b.client().await.leave().await.expect("B leaves");
        join(b, &others[1]).await;

        until_named(b, "B takes the other network's name", Some("home")).await;
        tokio::time::sleep(QUIET).await;
        for node in [b, &others[0], &others[1]] {
            assert_eq!(name_of(node).await.as_deref(), Some("home"));
        }
        assert_eq!(name_of(a).await.as_deref(), Some("reno"));
    })
    .await
}

/// A member on noos 0.1.40, which has no network names, still joins a network that has a name,
/// lists its members, and pings and is pinged; the members on this release still learn the name.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_on_the_previous_release_still_joins_lists_and_pings() {
    bounded(async {
        let a = spawn(NEW).await;
        let b = spawn(NEW).await;
        join(&b, &a).await;
        set(&a, Some("reno")).await;

        let old = spawn(OLD).await;
        join(&old, &a).await;
        set(&b, Some("basalt")).await;
        until_named(&a, "A learns B's change", Some("basalt")).await;
        assert_eq!(name_of(&old).await, None, "the old member learned nothing");

        let mut on_old = old.client().await;
        let network = on_old.network().await.expect("the old member's network");
        assert!(network.is_member(a.id()), "{network:?}");
        assert!(network.is_member(b.id()), "{network:?}");
        on_old.ping(a.id()).await.expect("the old member pings A");

        let mut on_a = a.client().await;
        let network = on_a.network().await.expect("A's network");
        assert!(network.is_member(old.id()), "{network:?}");
        on_a.ping(old.id()).await.expect("A pings the old member");
        b.client()
            .await
            .ping(old.id())
            .await
            .expect("B pings the old member");
    })
    .await
}

/// A member on noos 0.1.40 neither learns the name nor passes it on: it has none after A, which
/// reaches it, names the network, and C, offline while A names the network, comes back while only
/// the old member is there, and learns nothing; once A is back, C learns it.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_on_the_previous_release_does_not_pass_the_name_on() {
    bounded(async {
        let mut nodes = network_of(&[FIXED, OLD, NEW]).await;
        let c = nodes.pop().expect("C");
        let old = nodes.pop().expect("the old member");
        let a = nodes.pop().expect("A");

        let c_offline = c.stop().await;
        set(&a, Some("reno")).await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(name_of(&old).await, None, "the old member learned nothing");
        let a_offline = a.stop().await;

        let c = c_offline.start().await;
        c.client()
            .await
            .ping(old.id())
            .await
            .expect("C reaches the old member");
        tokio::time::sleep(QUIET).await;
        assert_eq!(name_of(&c).await, None, "the old member passed nothing on");

        let _a = a_offline.start_on_its_port().await;
        until_named(&c, "C learns the name from A", Some("reno")).await;
    })
    .await
}
