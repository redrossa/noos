use std::{
    process::Command,
    time::{Duration, Instant},
};

use noos_node::{Client, ENV_TEST_NETWORK_NAME_HOLD, Error, NetworkName};

use crate::common::{
    SETTLE_TIMEOUT, TestNode, a_reaches_the_old_member, bounded, join, network_name_of,
    set_network_name, until_network, until_network_named_by,
};
use crate::kinds::{FIXED, Kind, NEW, OLD, spawn_kind, spawn_kinds, three};

const QUIET: Duration = Duration::from_secs(3);

fn not_valid(input: &str) -> String {
    format!(
        "'{input}' is not a valid name; it takes 1 to 32 lowercase letters, digits and -, not \
         starting or ending with -"
    )
}

fn name(text: &str) -> NetworkName {
    text.parse().expect("a valid network name")
}

async fn spawn(kind: Kind) -> TestNode {
    spawn_kind(kind, noos_node::Shared::NetworkName).await
}

async fn reno_pair() -> (TestNode, TestNode) {
    let a = spawn(NEW).await;
    let b = spawn(NEW).await;
    join(&b, &a).await;
    set(&a, Some("reno")).await;
    (a, b)
}

async fn reno_network() -> Vec<TestNode> {
    let nodes = network_of(&[NEW, NEW]).await;
    set(&nodes[0], Some("reno")).await;
    until_named(&nodes[1], "B learns the name", Some("reno")).await;
    nodes
}

async fn set_apart(early: TestNode, late: TestNode, last: Option<&str>) -> (TestNode, TestNode) {
    let late_offline = late.stop().await;
    set(&early, Some("early")).await;
    let early_offline = early.stop().await;

    let late = late_offline.start_on_its_port().await;
    set(&late, last).await;
    let early = early_offline.start_on_its_port().await;
    (early, late)
}

async fn network_of(kinds: &[Kind]) -> Vec<TestNode> {
    let nodes = spawn_kinds(kinds, noos_node::Shared::NetworkName).await;
    for (at, joiner) in nodes.iter().enumerate().skip(1) {
        join(joiner, &nodes[0]).await;
        let mut on_joiner = joiner.client().await;
        on_joiner
            .ping(nodes[0].id())
            .await
            .expect("the joiner reaches its inviter");
        for earlier in &nodes[1..at] {
            until_network(
                &mut earlier.client().await,
                "an earlier member learns of the joiner",
                |network| network.is_member(joiner.id()),
            )
            .await;
            on_joiner
                .ping(earlier.id())
                .await
                .expect("the joiner reaches an earlier member");
        }
    }
    nodes
}

async fn name_of(node: &TestNode) -> Option<String> {
    network_name_of(node).await
}

async fn set(node: &TestNode, text: Option<&str>) {
    set_network_name(node, text).await;
}

async fn until_named(node: &TestNode, what: &str, expected: Option<&str>) {
    until_network_named_by(node, what, expected, Instant::now() + SETTLE_TIMEOUT).await;
}

async fn expect_not_in_network(client: &mut Client) {
    match client.network_name().await {
        Err(Error::NotInNetwork) => {}
        other => panic!("expected NotInNetwork, got {other:?}"),
    }
}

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

#[test]
fn anything_else_is_not_a_valid_network_name() {
    for text in [
        "",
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
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_network_has_no_name() {
    bounded(async {
        let nodes = network_of(&[NEW, NEW]).await;
        tokio::time::sleep(QUIET).await;

        for node in &nodes {
            assert_eq!(name_of(node).await, None);
        }
    })
    .await;
}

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
                until_network_named_by(node, what, expected, deadline).await;
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn clearing_a_network_with_no_name_is_no_failure() {
    bounded(async {
        let nodes = network_of(&[NEW, NEW]).await;

        set(&nodes[1], None).await;
        assert_eq!(name_of(&nodes[1]).await, None);
        tokio::time::sleep(QUIET).await;
        assert_eq!(name_of(&nodes[0]).await, None);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_joins_learns_the_name() {
    bounded(async {
        let (_a, b) = reno_pair().await;
        until_named(&b, "B learns the name", Some("reno")).await;

        let c = spawn(NEW).await;
        join(&c, &b).await;
        until_named(&c, "C, which joined through B, learns it", Some("reno")).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_was_offline_learns_the_name_from_any_member_that_has_it() {
    bounded(async {
        let (a, b, c) = three(network_of(&[NEW, NEW, NEW]).await);

        let c_offline = c.stop().await;
        set(&a, Some("reno")).await;
        until_named(&b, "B learns the name from A", Some("reno")).await;
        let _a_offline = a.stop().await;

        let c = c_offline.start().await;
        until_named(&c, "C learns the name from B", Some("reno")).await;
    })
    .await;
}

fn greater_first(mut nodes: Vec<TestNode>) -> (TestNode, TestNode) {
    let second = nodes.pop().expect("two nodes");
    let first = nodes.pop().expect("two nodes");
    if first.id() > second.id() {
        (first, second)
    } else {
        (second, first)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn of_names_set_apart_every_member_ends_with_the_one_set_last() {
    bounded(async {
        let (early, late) = greater_first(network_of(&[FIXED, FIXED]).await);

        let (early, late) = set_apart(early, late, Some("late")).await;

        until_named(&early, "the member that set it first", Some("late")).await;
        until_named(&late, "the member that set it last", Some("late")).await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(name_of(&early).await.as_deref(), Some("late"));
        assert_eq!(name_of(&late).await.as_deref(), Some("late"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clear_made_last_wins_over_a_name_set_apart_before_it() {
    bounded(async {
        let (early, late) = greater_first(network_of(&[FIXED, FIXED]).await);
        set(&late, Some("reno")).await;
        until_named(&early, "both have the first name", Some("reno")).await;

        let (early, late) = set_apart(early, late, None).await;

        until_named(&early, "the member that renamed it first", None).await;
        until_named(&late, "the member that cleared it last", None).await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(name_of(&early).await, None);
        assert_eq!(name_of(&late).await, None);
    })
    .await;
}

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
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_forgets_the_name() {
    bounded(async {
        let nodes = reno_network().await;
        let [_a, b] = nodes.as_slice() else {
            unreachable!("two nodes")
        };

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
    .await;
}

async fn b_joins_another_network_and_takes_its_name(nodes: &[TestNode]) {
    let [a, b] = nodes else {
        unreachable!("two nodes")
    };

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
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_joins_another_network_takes_its_name() {
    bounded(async {
        b_joins_another_network_and_takes_its_name(&reno_network().await).await;
    })
    .await;
}

const HELD: &str =
    "network_name::a_node_that_joins_another_network_takes_its_name_when_no_exchange_brings_it";

#[test]
fn a_node_that_joins_another_network_takes_its_name_when_no_exchange_brings_it() {
    if std::env::var_os(ENV_TEST_NETWORK_NAME_HOLD).is_some_and(|value| value == "2") {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(bounded(async {
                b_joins_another_network_and_takes_its_name(&reno_network().await).await;
            }));
        return;
    }

    let output = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", HELD, "--nocapture", "--color=never"])
        .env(ENV_TEST_NETWORK_NAME_HOLD, "2")
        .output()
        .expect("run this test again with B's second network's exchanges held");
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    print!("{printed}");
    assert!(
        output.status.success(),
        "with every network-name exchange of B's second network held, it failed:\n{printed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_on_the_previous_release_still_joins_lists_and_pings() {
    bounded(async {
        let (a, b) = reno_pair().await;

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
        a_reaches_the_old_member(&mut on_a, &old).await;
        b.client()
            .await
            .ping(old.id())
            .await
            .expect("B pings the old member");
    })
    .await;
}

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
    .await;
}
