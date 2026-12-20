//! Names: what a node's name may be, the name a node takes from its hostname, the name its owner
//! sets or clears and keeps across restarts, and how members learn each other's.
//!
//! Every node here has the hostname the test gives it, [`Config::test_hostname`], so the name it
//! has until its owner sets or clears one is known.

use std::time::Duration;

use noos_node::{Client, Config, Error, NamedNode, NodeId, NodeName};

use crate::common::{SETTLE_TIMEOUT, TestNode, bounded, issue, spawn_changing_config};

/// What a node says a name that isn't valid is.
fn not_valid(input: &str) -> String {
    format!(
        "'{input}' is not a valid name; it takes 1 to 32 lowercase letters, digits and -, not \
         starting or ending with -"
    )
}

fn name(text: &str) -> NodeName {
    text.parse().expect("a valid name")
}

/// A node with the hostname `hostname`, and the rest of its config changed by `change`.
async fn named_by_host(hostname: &str, change: impl FnOnce(&mut Config)) -> TestNode {
    let hostname = hostname.to_owned();
    spawn_changing_config(|config| {
        config.test_hostname = Some(hostname);
        change(config);
    })
    .await
}

/// `node`'s name, as `noos name` asks for it.
async fn name_of(node: &TestNode) -> Option<NodeName> {
    node.client()
        .await
        .name()
        .await
        .expect("the node says its name")
}

/// Give `node` the name `text`, or clear its name, as `noos name` asks.
async fn set_name(node: &TestNode, text: Option<&str>) {
    let name = text.map(name);
    node.client()
        .await
        .set_name(name.as_ref())
        .await
        .expect("the node takes its name");
}

/// The names `node` knows, as `(node, name)`.
async fn names(client: &mut Client) -> Vec<(NodeId, String)> {
    client
        .names()
        .await
        .expect("the node reports the names it knows")
        .into_iter()
        .map(|NamedNode { node, name }| (node, name.as_str().to_owned()))
        .collect()
}

/// `entries`, ordered by node ID, as [`Client::names`] orders them.
fn by_id(entries: &[(NodeId, &str)]) -> Vec<(NodeId, String)> {
    let mut entries: Vec<(NodeId, String)> = entries
        .iter()
        .map(|(node, name)| (*node, (*name).to_owned()))
        .collect();
    entries.sort();
    entries
}

/// Ask `client`'s node for the names it knows until they are `expected`, for up to
/// [`SETTLE_TIMEOUT`], 10 seconds, the time a member has to learn a name.
async fn until_names(client: &mut Client, what: &str, expected: &[(NodeId, String)]) {
    let deadline = std::time::Instant::now() + SETTLE_TIMEOUT;
    loop {
        let known = names(client).await;
        if known == expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: after {SETTLE_TIMEOUT:?} the node knows {known:?}, not {expected:?}",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `joiner` joins `inviter`'s network with one of its codes.
async fn join(joiner: &TestNode, inviter: &TestNode) {
    let invite = issue(inviter).await;
    joiner
        .client()
        .await
        .join(&invite)
        .await
        .expect("join the inviter");
}

/// A name is 1 to 32 lowercase ASCII letters, digits and `-`, not starting or ending with `-`, and
/// it reads back as it was given.
#[test]
fn a_name_is_1_to_32_lowercase_letters_digits_and_dashes() {
    for text in [
        "a",
        "0",
        "forge",
        "forge-2",
        "a-b-c",
        "a--b",
        "123",
        // 32 characters, the most a name may have.
        "abcdefghijklmnopqrstuvwxyz012345",
    ] {
        let parsed: NodeName = text
            .parse()
            .unwrap_or_else(|err| panic!("{text:?} is a valid name: {err}"));
        assert_eq!(parsed.as_str(), text);
        assert_eq!(parsed.to_string(), text);
    }
    assert_eq!(NodeName::MAX_LEN, 32);
}

/// Anything else is not a name, and the error says what a name takes.
#[test]
fn anything_else_is_not_a_valid_name() {
    for text in [
        "",
        // 33 characters.
        "abcdefghijklmnopqrstuvwxyz0123456",
        "-forge",
        "forge-",
        "-",
        "--",
        "Forge",
        "FORGE",
        "forge_2",
        "forge.local",
        "for ge",
        " forge",
        "forge\n",
        "café",
        "forge:web",
        // A full node ID is 64 characters, too long for a name.
        "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6",
    ] {
        let err = text
            .parse::<NodeName>()
            .expect_err(&format!("{text:?} is not a valid name"));
        assert!(
            matches!(&err, Error::InvalidNodeName { input } if input == text),
            "{err:?}"
        );
        assert_eq!(err.to_string(), not_valid(text));
    }
}

/// A hostname is made a name by lowercasing it, replacing every character that isn't a letter,
/// digit or `-` with one `-`, cutting it to 32 characters, and removing leading and trailing `-`.
#[test]
fn a_hostname_becomes_a_name() {
    let thirty_one = "a".repeat(31);
    let cases: Vec<(String, String)> = [
        ("forge", "forge"),
        ("Forge", "forge"),
        ("FORGE-2", "forge-2"),
        ("My_Laptop.local", "my-laptop-local"),
        ("Reno's MacBook Pro", "reno-s-macbook-pro"),
        ("DESKTOP-4F2K9QX", "desktop-4f2k9qx"),
        ("-x-", "x"),
        ("..forge..", "forge"),
        ("--a--b--", "a--b"),
        ("  desk top  ", "desk-top"),
        ("Café", "caf"),
        ("0", "0"),
    ]
    .into_iter()
    .map(|(hostname, name)| (hostname.to_owned(), name.to_owned()))
    .chain([
        // Cut to 32 characters.
        ("a".repeat(40), "a".repeat(32)),
        // Cut first, then the `-` the cut left at the end removed.
        (format!("{thirty_one}-bbbb"), thirty_one.clone()),
        // The leading `-` counts towards the 32 before it is removed.
        (format!("-{}", "a".repeat(40)), thirty_one.clone()),
        // Each character is replaced by one `-`, whatever its length in bytes.
        (format!("{}abc", "é".repeat(20)), "abc".to_owned()),
    ])
    .collect();

    for (hostname, expected) in cases {
        assert_eq!(
            NodeName::from_hostname(&hostname),
            Some(name(&expected)),
            "{hostname:?}"
        );
    }
}

/// A hostname that leaves nothing gives no name.
#[test]
fn a_hostname_that_leaves_nothing_gives_no_name() {
    for hostname in ["", "-", "...", "___", "   ", "ÄÖÜ", "-.-"] {
        assert_eq!(NodeName::from_hostname(hostname), None, "{hostname:?}");
    }
}

/// Until its owner sets or clears one, a node's name is its hostname made a name; a hostname that
/// leaves nothing gives it none.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_is_named_after_its_hostname() {
    bounded(async {
        let node = named_by_host("Forge.Local", |_| ()).await;
        assert_eq!(name_of(&node).await, Some(name("forge-local")));

        let nameless = named_by_host("...", |_| ()).await;
        assert_eq!(name_of(&nameless).await, None);
    })
    .await;
}

/// The owner sets a name, sets another, and clears it.
#[tokio::test(flavor = "multi_thread")]
async fn the_owner_sets_and_clears_the_name() {
    bounded(async {
        let node = named_by_host("alpha", |_| ()).await;

        set_name(&node, Some("studio")).await;
        assert_eq!(name_of(&node).await, Some(name("studio")));

        set_name(&node, Some("studio-2")).await;
        assert_eq!(name_of(&node).await, Some(name("studio-2")));

        set_name(&node, None).await;
        assert_eq!(name_of(&node).await, None);
    })
    .await;
}

/// A name the owner set stays across restarts, whatever the hostname is then.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_was_set_is_kept_across_restarts() {
    bounded(async {
        let node = named_by_host("alpha", |_| ()).await;
        set_name(&node, Some("studio")).await;

        let mut stopped = node.stop().await;
        stopped.config.test_hostname = Some("beta".to_owned());
        let node = stopped.start().await;

        assert_eq!(name_of(&node).await, Some(name("studio")));
    })
    .await;
}

/// A name the owner cleared stays cleared across restarts: the hostname doesn't come back.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_was_cleared_stays_cleared_across_restarts() {
    bounded(async {
        let node = named_by_host("alpha", |_| ()).await;
        set_name(&node, None).await;

        let stopped = node.stop().await;
        let node = stopped.start().await;
        assert_eq!(name_of(&node).await, None, "the same hostname");

        let mut stopped = node.stop().await;
        stopped.config.test_hostname = Some("beta".to_owned());
        let node = stopped.start().await;
        assert_eq!(name_of(&node).await, None, "another hostname");
    })
    .await;
}

/// A node whose owner never set or cleared its name takes it from its hostname as it is each time
/// the node starts.
#[tokio::test(flavor = "multi_thread")]
async fn an_unset_name_follows_the_hostname_at_each_start() {
    bounded(async {
        let node = named_by_host("alpha", |_| ()).await;
        assert_eq!(name_of(&node).await, Some(name("alpha")));

        let mut stopped = node.stop().await;
        stopped.config.test_hostname = Some("Beta".to_owned());
        let node = stopped.start().await;

        assert_eq!(name_of(&node).await, Some(name("beta")));
    })
    .await;
}

/// A node in no network knows its own name alone, or none.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_in_no_network_knows_its_own_name() {
    bounded(async {
        let node = named_by_host("alpha", |_| ()).await;
        let mut client = node.client().await;
        assert_eq!(names(&mut client).await, by_id(&[(node.id(), "alpha")]));

        set_name(&node, None).await;
        assert_eq!(names(&mut client).await, []);
    })
    .await;
}

/// Two nodes that join learn each other's names within 10 seconds, and a change to a name, or its
/// clearing, within 10 seconds of it.
#[tokio::test(flavor = "multi_thread")]
async fn members_learn_a_name_and_its_changes_within_10_seconds() {
    bounded(async {
        let a = named_by_host("alpha", |_| ()).await;
        let b = named_by_host("beta", |_| ()).await;
        join(&b, &a).await;
        let mut on_a = a.client().await;
        let mut on_b = b.client().await;

        let both = by_id(&[(a.id(), "alpha"), (b.id(), "beta")]);
        until_names(&mut on_a, "A learns B's name", &both).await;
        until_names(&mut on_b, "B learns A's name", &both).await;

        set_name(&a, Some("studio")).await;
        let renamed = by_id(&[(a.id(), "studio"), (b.id(), "beta")]);
        until_names(&mut on_b, "B learns A's new name", &renamed).await;
        assert_eq!(names(&mut on_a).await, renamed);

        set_name(&a, None).await;
        let cleared = by_id(&[(b.id(), "beta")]);
        until_names(&mut on_b, "B learns A has no name", &cleared).await;
        assert_eq!(names(&mut on_a).await, cleared);

        set_name(&b, Some("gamma")).await;
        until_names(
            &mut on_a,
            "A learns B's new name",
            &by_id(&[(b.id(), "gamma")]),
        )
        .await;
    })
    .await;
}

/// Every member learns a name, not only the node that invited it: the third node of a network
/// learns the names of both others, and they learn its.
#[tokio::test(flavor = "multi_thread")]
async fn every_member_learns_every_name() {
    bounded(async {
        let a = named_by_host("alpha", |_| ()).await;
        let b = named_by_host("beta", |_| ()).await;
        let c = named_by_host("gamma", |_| ()).await;
        join(&b, &a).await;
        join(&c, &a).await;

        let all = by_id(&[(a.id(), "alpha"), (b.id(), "beta"), (c.id(), "gamma")]);
        for node in [&a, &b, &c] {
            until_names(&mut node.client().await, "every name", &all).await;
        }

        set_name(&c, Some("delta")).await;
        let renamed = by_id(&[(a.id(), "alpha"), (b.id(), "beta"), (c.id(), "delta")]);
        until_names(&mut b.client().await, "B learns C's new name", &renamed).await;
    })
    .await;
}

/// A member that was offline while a node's name changed learns it when it next reaches that node:
/// here, as it starts again.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_was_offline_learns_a_name_when_it_next_reaches_the_node() {
    bounded(async {
        let a = named_by_host("alpha", |_| ()).await;
        let b = named_by_host("beta", |_| ()).await;
        join(&b, &a).await;
        until_names(
            &mut b.client().await,
            "B learns A's name",
            &by_id(&[(a.id(), "alpha"), (b.id(), "beta")]),
        )
        .await;

        let stopped = b.stop().await;
        set_name(&a, Some("studio")).await;
        let b = stopped.start().await;

        until_names(
            &mut b.client().await,
            "B learns A's name once it is back",
            &by_id(&[(a.id(), "studio"), (b.id(), "beta")]),
        )
        .await;
    })
    .await;
}

/// A member that leaves the network is no longer named, so its name names no node.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_leaves_is_no_longer_named() {
    bounded(async {
        let a = named_by_host("alpha", |_| ()).await;
        let b = named_by_host("beta", |_| ()).await;
        join(&b, &a).await;
        let mut on_a = a.client().await;
        until_names(
            &mut on_a,
            "A learns B's name",
            &by_id(&[(a.id(), "alpha"), (b.id(), "beta")]),
        )
        .await;

        b.client().await.leave().await.expect("B leaves");

        until_names(
            &mut on_a,
            "A forgets B's name",
            &by_id(&[(a.id(), "alpha")]),
        )
        .await;
    })
    .await;
}

/// A member on noos 0.1.33, which has no names, still joins, and is never named, whatever its
/// hostname. The members on this release still learn each other's names.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_on_the_previous_release_has_no_name() {
    bounded(async {
        let a = named_by_host("alpha", |_| ()).await;
        let old = named_by_host("old-box", |config| {
            config.withhold(noos_node::Shared::Names);
        })
        .await;
        let b = named_by_host("beta", |_| ()).await;
        join(&old, &a).await;
        join(&b, &a).await;
        let mut on_a = a.client().await;

        let current = by_id(&[(a.id(), "alpha"), (b.id(), "beta")]);
        until_names(&mut on_a, "A learns B's name", &current).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(names(&mut on_a).await, current, "the old member has none");

        let network = on_a.network().await.expect("A's network");
        assert!(network.is_member(old.id()), "{network:?}");
        on_a.ping(old.id()).await.expect("A pings the old member");
        old.client()
            .await
            .ping(a.id())
            .await
            .expect("the old member pings A");
    })
    .await;
}
