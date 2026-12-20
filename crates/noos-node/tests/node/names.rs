use std::time::Duration;

use noos_node::{Client, Config, Error, NamedNode, NodeId, NodeName};

use crate::common::{SETTLE_TIMEOUT, TestNode, bounded, issue, spawn_changing_config};

fn not_valid(input: &str) -> String {
    format!(
        "'{input}' is not a valid name; it takes 1 to 32 lowercase letters, digits and -, not \
         starting or ending with -"
    )
}

fn name(text: &str) -> NodeName {
    text.parse().expect("a valid name")
}

async fn named_by_host(hostname: &str, change: impl FnOnce(&mut Config)) -> TestNode {
    let hostname = hostname.to_owned();
    spawn_changing_config(|config| {
        config.test_hostname = Some(hostname);
        change(config);
    })
    .await
}

async fn name_of(node: &TestNode) -> Option<NodeName> {
    node.client()
        .await
        .name()
        .await
        .expect("the node says its name")
}

async fn set_name(node: &TestNode, text: Option<&str>) {
    let name = text.map(name);
    node.client()
        .await
        .set_name(name.as_ref())
        .await
        .expect("the node takes its name");
}

async fn names(client: &mut Client) -> Vec<(NodeId, String)> {
    client
        .names()
        .await
        .expect("the node reports the names it knows")
        .into_iter()
        .map(|NamedNode { node, name }| (node, name.as_str().to_owned()))
        .collect()
}

fn by_id(entries: &[(NodeId, &str)]) -> Vec<(NodeId, String)> {
    let mut entries: Vec<(NodeId, String)> = entries
        .iter()
        .map(|(node, name)| (*node, (*name).to_owned()))
        .collect();
    entries.sort();
    entries
}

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

async fn join(joiner: &TestNode, inviter: &TestNode) {
    let invite = issue(inviter).await;
    joiner
        .client()
        .await
        .join(&invite)
        .await
        .expect("join the inviter");
}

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

#[test]
fn anything_else_is_not_a_valid_name() {
    for text in [
        "",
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
        ("a".repeat(40), "a".repeat(32)),
        (format!("{thirty_one}-bbbb"), thirty_one.clone()),
        (format!("-{}", "a".repeat(40)), thirty_one.clone()),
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

#[test]
fn a_hostname_that_leaves_nothing_gives_no_name() {
    for hostname in ["", "-", "...", "___", "   ", "ÄÖÜ", "-.-"] {
        assert_eq!(NodeName::from_hostname(hostname), None, "{hostname:?}");
    }
}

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
