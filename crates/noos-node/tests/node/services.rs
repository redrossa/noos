//! Names: how a node gives the names it exposes to its members, and to nobody else, on
//! `noos/services/1`, and what it reports of them.

use std::time::Duration;

use noos_node::{Config, NodeId, Service, SocketName, TcpAddress};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::common::{
    SETTLE_TIMEOUT, TestNode, bounded, issue, seeded_config, spawn_changing_config,
};
use crate::protocols::{Peer, read_frame, refusal, write_frame};

/// The ALPN members give each other their names on, spelled out here rather than read from the
/// crate: it is the name another implementation dials, so renaming it has to be a decision.
const SERVICES_ALPN: &[u8] = b"noos/services/1";

/// The messages on the services protocol, spelled out for the same reason: the order of the
/// variants is part of the encoding.
#[derive(Debug, Serialize, Deserialize)]
enum ServicesWire {
    /// What the dialler sends: the network it claims, and the names it exposes.
    Names {
        network: [u8; 16],
        names: Vec<String>,
    },
    /// The answerer's names, once it has kept the dialler's.
    Answer { names: Vec<String> },
}

/// What follows a [`ServicesWire`] message in its frame, from a node on this release: the newest
/// event the sender knows for each name, ordered by name. A node on noos 0.1.37 or earlier sends
/// nothing there, and reads the message without it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TimesWire {
    events: Vec<EventWire>,
}

/// One event: `node` exposed `name`, or unexposed it, `at` milliseconds since the Unix epoch by
/// its clock.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct EventWire {
    name: String,
    at: u64,
    node: [u8; 32],
    exposed: bool,
}

/// An event on the wire.
fn event(name: &str, at: u64, node: NodeId, exposed: bool) -> EventWire {
    EventWire {
        name: name.to_owned(),
        at,
        node: *iroh::EndpointId::from(node).as_bytes(),
        exposed,
    }
}

fn name(text: &str) -> SocketName {
    text.parse().expect("a valid name")
}

/// Expose `text` on `node`, at a TCP address nothing need listen on.
async fn expose(node: &TestNode, text: &str) {
    let address: TcpAddress = "tcp:127.0.0.1:1".parse().expect("a TCP address");
    node.client()
        .await
        .expose_tcp(&name(text), &address)
        .await
        .expect("expose a name");
}

async fn services(node: &TestNode) -> Vec<Service> {
    node.client()
        .await
        .services()
        .await
        .expect("the node lists its services")
}

/// Stop exposing `text` on `node`.
async fn unexpose(node: &TestNode, text: &str) {
    node.client()
        .await
        .unexpose(&name(text))
        .await
        .expect("unexpose a name");
}

/// The names `node` exposes itself, as `noos exposed` lists them.
async fn exposed_here(node: &TestNode) -> Vec<String> {
    node.client()
        .await
        .exposed()
        .await
        .expect("the node lists what it exposes")
        .into_iter()
        .map(|exposed| exposed.name.to_string())
        .collect()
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

/// A node whose config `change` changed.
async fn node_with(change: impl FnOnce(&mut Config)) -> TestNode {
    spawn_changing_config(change).await
}

/// Wait until `node` lists `text` as exposed by exactly `expected`, in node ID order, and fail
/// with what it lists if that doesn't happen within [`SETTLE_TIMEOUT`].
async fn until_exposing(node: &TestNode, text: &str, expected: &[NodeId], what: &str) {
    let mut expected = expected.to_vec();
    expected.sort();
    let deadline = std::time::Instant::now() + SETTLE_TIMEOUT;
    loop {
        let listed = services(node).await;
        if exposing(&listed, text) == expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: after {SETTLE_TIMEOUT:?} the node lists {listed:?}, not {text} by {expected:?}",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Wait until `node` no longer exposes `text` itself.
async fn until_not_exposed_here(node: &TestNode, text: &str, what: &str) {
    let deadline = std::time::Instant::now() + SETTLE_TIMEOUT;
    loop {
        let here = exposed_here(node).await;
        if !here.iter().any(|exposed| exposed == text) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: after {SETTLE_TIMEOUT:?} the node still exposes {here:?}",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A pause long enough for two exposes in a row to be at different times by the clock.
async fn tick() {
    tokio::time::sleep(Duration::from_millis(5)).await;
}

/// Write `message`, then `tail`, as one frame.
async fn write_frame_with<W, M, T>(writer: &mut W, message: &M, tail: &T)
where
    W: AsyncWrite + Unpin,
    M: Serialize,
    T: Serialize,
{
    let mut body = postcard::to_allocvec(message).expect("encode a message");
    body.extend(postcard::to_allocvec(tail).expect("encode what follows it"));
    let len = u32::try_from(body.len()).expect("a message fits a frame");
    writer
        .write_all(&len.to_be_bytes())
        .await
        .expect("write a length");
    writer.write_all(&body).await.expect("write a frame");
    writer.flush().await.expect("flush a frame");
}

/// Read one frame as a message and what follows it in the frame, if anything does.
async fn read_frame_with<R, M, T>(reader: &mut R) -> (M, Option<T>)
where
    R: AsyncRead + Unpin,
    M: serde::de::DeserializeOwned,
    T: serde::de::DeserializeOwned,
{
    let mut len = [0u8; 4];
    reader
        .read_exact(&mut len)
        .await
        .expect("read a frame length");
    let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
    reader.read_exact(&mut body).await.expect("read a frame");

    let (message, rest) = postcard::take_from_bytes(&body).expect("decode a message");
    let tail = (!rest.is_empty()).then(|| postcard::from_bytes(rest).expect("decode the rest"));
    (message, tail)
}

/// The nodes `services` lists for `text`, or none.
fn exposing(services: &[Service], text: &str) -> Vec<NodeId> {
    services
        .iter()
        .find(|service| service.name.as_str() == text)
        .map(|service| service.nodes.clone())
        .unwrap_or_default()
}

/// A node that isn't in the network is refused before it is given anything, and the names it
/// gave are never listed.
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_is_given_no_names_and_its_names_are_never_listed() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let a = TestNode::spawn_in(config, dir).await;
        expose(&a, "web").await;
        let stranger = Peer::bind().await;

        let connection = stranger
            .dial(a.addr(), SERVICES_ALPN)
            .await
            .expect("a node offers the services protocol to anyone who asks");
        let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
        write_frame(
            &mut send,
            &ServicesWire::Names {
                network: *network.as_bytes(),
                names: vec!["evil".to_owned()],
            },
        )
        .await
        .expect("give names");

        let reason = refusal(&connection).await;
        assert!(reason.contains("not a member"), "refused: {reason:?}");
        let rest = recv.read_to_end(1 << 16).await.unwrap_or_default();
        assert!(rest.is_empty(), "nothing was sent before the refusal");

        let listed = services(&a).await;
        assert_eq!(exposing(&listed, "evil"), [], "{listed:?}");
        assert_eq!(exposing(&listed, "web"), [a.id()], "{listed:?}");

        stranger.close().await;
        member.close().await;
    })
    .await
}

/// A member that gives its names is given this node's, names alone, and is listed with its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_gives_its_names_is_given_this_nodes() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let a = TestNode::spawn_in(config, dir).await;
        expose(&a, "web").await;
        expose(&a, "api").await;

        let connection = member
            .dial(a.addr(), SERVICES_ALPN)
            .await
            .expect("a member may open the services protocol");
        let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
        write_frame(
            &mut send,
            &ServicesWire::Names {
                network: *network.as_bytes(),
                names: vec!["db".to_owned(), "web".to_owned()],
            },
        )
        .await
        .expect("give names");
        send.finish().expect("finish the stream");

        let ServicesWire::Answer { names } = read_frame(&mut recv).await else {
            panic!("a member's names are answered with this node's");
        };
        assert_eq!(names, ["api", "web"]);
        connection.close(0u32.into(), b"done");

        // The member gave no times, as a member on the previous release doesn't, so its `web` is
        // used only while no node on this release exposes it, and this node does.
        let listed = services(&a).await;
        assert_eq!(exposing(&listed, "db"), [member.id()], "{listed:?}");
        assert_eq!(exposing(&listed, "web"), [a.id()], "{listed:?}");
        assert_eq!(exposing(&listed, "api"), [a.id()], "{listed:?}");
        let names: Vec<&str> = listed.iter().map(|service| service.name.as_str()).collect();
        assert_eq!(names, ["api", "db", "web"], "ordered by name");

        member.close().await;
    })
    .await
}

/// A member is given, after this node's names in the answer, the newest event this node knows for
/// each name: here its own, when it exposed each name it exposes and unexposed the one it gave
/// up, by its clock.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_is_given_when_each_name_was_exposed_and_unexposed() {
    bounded(async {
        let member = Peer::bind().await;
        let (mut config, network, dir) = seeded_config(&[member.addr()]);
        config.test_exposed_at = Some(1_000);
        let a = TestNode::spawn_in(config, dir).await;
        expose(&a, "web").await;
        expose(&a, "old").await;
        unexpose(&a, "old").await;
        expose(&a, "api").await;

        let connection = member
            .dial(a.addr(), SERVICES_ALPN)
            .await
            .expect("a member may open the services protocol");
        let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
        write_frame(
            &mut send,
            &ServicesWire::Names {
                network: *network.as_bytes(),
                names: vec![],
            },
        )
        .await
        .expect("give names");
        send.finish().expect("finish the stream");

        let (answer, times) = read_frame_with::<_, ServicesWire, TimesWire>(&mut recv).await;
        let ServicesWire::Answer { names } = answer else {
            panic!("a member's names are answered with this node's");
        };
        assert_eq!(names, ["api", "web"]);
        assert_eq!(
            times,
            Some(TimesWire {
                events: vec![
                    event("api", 1_000, a.id(), true),
                    event("old", 1_000, a.id(), false),
                    event("web", 1_000, a.id(), true),
                ],
            })
        );
        connection.close(0u32.into(), b"done");

        member.close().await;
    })
    .await
}

/// A member that gives a name with a later time than this node exposed it at takes it over: this
/// node stops exposing it and lists the member.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_gives_a_later_time_for_a_name_takes_it_over() {
    bounded(async {
        let member = Peer::bind().await;
        let (mut config, network, dir) = seeded_config(&[member.addr()]);
        config.test_exposed_at = Some(1_000);
        let a = TestNode::spawn_in(config, dir).await;
        expose(&a, "web").await;
        expose(&a, "api").await;

        let connection = member
            .dial(a.addr(), SERVICES_ALPN)
            .await
            .expect("a member may open the services protocol");
        let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
        write_frame_with(
            &mut send,
            &ServicesWire::Names {
                network: *network.as_bytes(),
                names: vec!["web".to_owned()],
            },
            &TimesWire {
                events: vec![event("web", 2_000, member.id(), true)],
            },
        )
        .await;
        send.finish().expect("finish the stream");
        let _: ServicesWire = read_frame(&mut recv).await;
        connection.close(0u32.into(), b"done");

        until_not_exposed_here(&a, "web", "A gives web up").await;
        let listed = services(&a).await;
        assert_eq!(exposing(&listed, "web"), [member.id()], "{listed:?}");
        assert_eq!(exposing(&listed, "api"), [a.id()], "{listed:?}");

        member.close().await;
    })
    .await
}

/// When a node exposes a name another member exposes, every member ends with only the new node
/// exposing it, and the node it was taken from no longer exposes it, also after it restarts.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_exposed_on_another_member_moves_to_it() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        let c = TestNode::spawn().await;
        join(&b, &a).await;
        join(&c, &a).await;
        expose(&a, "web").await;
        until_exposing(&c, "web", &[a.id()], "C learns A's web").await;

        tick().await;
        expose(&b, "web").await;

        for (node, what) in [(&a, "A"), (&b, "B"), (&c, "C")] {
            until_exposing(node, "web", &[b.id()], &format!("{what} lists B's web")).await;
        }
        until_not_exposed_here(&a, "web", "A gives web up").await;

        let a = a.restart().await;
        assert_eq!(
            exposed_here(&a).await,
            Vec::<String>::new(),
            "after a restart"
        );
        until_exposing(&a, "web", &[b.id()], "A lists B's web after a restart").await;
    })
    .await
}

/// A member that was offline while a name was taken from it gives it up when it next reaches the
/// node that took it.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_was_offline_gives_up_a_name_taken_while_it_was_away() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        join(&b, &a).await;
        expose(&a, "web").await;
        until_exposing(&b, "web", &[a.id()], "B learns A's web").await;

        let stopped = a.stop().await;
        expose(&b, "web").await;
        until_exposing(&b, "web", &[b.id()], "B lists its own web").await;
        let a = stopped.start().await;

        until_not_exposed_here(&a, "web", "A gives web up once it is back").await;
        until_exposing(&a, "web", &[b.id()], "A lists B's web").await;
    })
    .await
}

/// A free UDP port, for a node that starts again where its members can still reach it.
fn free_port() -> u16 {
    std::net::UdpSocket::bind(("0.0.0.0", 0))
        .and_then(|socket| socket.local_addr())
        .expect("bind a UDP socket to find a free port")
        .port()
}

/// Two members, A with its clock at `a_clock` and B at `b_clock`, that each expose `web` while
/// the other is stopped, A first, and then both run again. Each keeps its port, so the other can
/// reach it once both run.
async fn exposed_apart(a_clock: u64, b_clock: u64) -> (TestNode, TestNode) {
    let a = node_with(|config| {
        config.test_exposed_at = Some(a_clock);
        config.bind_port = Some(free_port());
    })
    .await;
    let b = node_with(|config| {
        config.test_exposed_at = Some(b_clock);
        config.bind_port = Some(free_port());
    })
    .await;
    join(&b, &a).await;

    // Each exposes `web` while the other is stopped, A first.
    let b_stopped = b.stop().await;
    expose(&a, "web").await;
    let a_stopped = a.stop().await;
    let b = b_stopped.start_on_its_port().await;
    expose(&b, "web").await;
    let a = a_stopped.start_on_its_port().await;

    (a, b)
}

/// Of names exposed while members can't reach each other, every member ends with the one exposed
/// last by the clock of the node that exposed it, even when that one was exposed first.
#[tokio::test(flavor = "multi_thread")]
async fn of_names_exposed_apart_the_one_exposed_last_by_its_clock_wins() {
    bounded(async {
        let (a, b) = exposed_apart(2_000, 1_000).await;

        for (node, what) in [(&a, "A"), (&b, "B")] {
            until_exposing(node, "web", &[a.id()], &format!("{what} lists A's web")).await;
        }
        until_not_exposed_here(&b, "web", "B gives web up").await;
        assert_eq!(exposed_here(&a).await, ["web"]);
    })
    .await
}

/// Of names exposed apart at the same time, the one on the greater node ID wins.
#[tokio::test(flavor = "multi_thread")]
async fn of_names_exposed_apart_at_the_same_time_the_greater_node_id_wins() {
    bounded(async {
        let (a, b) = exposed_apart(1_000, 1_000).await;
        let (winner, loser) = if a.id() > b.id() { (&a, &b) } else { (&b, &a) };

        for (node, what) in [(&a, "A"), (&b, "B")] {
            until_exposing(
                node,
                "web",
                &[winner.id()],
                &format!("{what} lists the winner"),
            )
            .await;
        }
        until_not_exposed_here(loser, "web", "the other gives web up").await;
    })
    .await
}

/// Exposing a name again counts as exposing it anew: a node takes back a name taken from it.
#[tokio::test(flavor = "multi_thread")]
async fn exposing_a_name_again_takes_it_back() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        join(&b, &a).await;
        expose(&a, "web").await;
        until_exposing(&b, "web", &[a.id()], "B learns A's web").await;
        tick().await;
        expose(&b, "web").await;
        until_exposing(&a, "web", &[b.id()], "A lists B's web").await;

        tick().await;
        expose(&a, "web").await;

        for (node, what) in [(&a, "A"), (&b, "B")] {
            until_exposing(
                node,
                "web",
                &[a.id()],
                &format!("{what} lists A's web again"),
            )
            .await;
        }
        until_not_exposed_here(&b, "web", "B gives web up").await;
    })
    .await
}

/// `noos unexpose` on the node that has the name removes it from the network, and the node it was
/// taken from doesn't get it back.
#[tokio::test(flavor = "multi_thread")]
async fn unexposing_a_taken_name_removes_it_and_the_node_it_was_taken_from_does_not_get_it_back() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        join(&b, &a).await;
        expose(&a, "web").await;
        until_exposing(&b, "web", &[a.id()], "B learns A's web").await;
        tick().await;
        expose(&b, "web").await;
        until_exposing(&a, "web", &[b.id()], "A lists B's web").await;

        tick().await;
        unexpose(&b, "web").await;

        for (node, what) in [(&a, "A"), (&b, "B")] {
            until_exposing(node, "web", &[], &format!("{what} lists no web")).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(exposing(&services(&a).await, "web"), [], "still none");
        assert_eq!(exposed_here(&a).await, Vec::<String>::new());
    })
    .await
}

/// A node that was offline while its name was taken and then unexposed doesn't get it back when
/// it returns: it gives it up too.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_offline_through_a_takeover_and_unexpose_does_not_get_the_name_back() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        join(&b, &a).await;
        expose(&a, "web").await;
        until_exposing(&b, "web", &[a.id()], "B learns A's web").await;

        let stopped = a.stop().await;
        tick().await;
        expose(&b, "web").await;
        tick().await;
        unexpose(&b, "web").await;
        until_exposing(&b, "web", &[], "B lists no web").await;
        let a = stopped.start().await;

        until_not_exposed_here(&a, "web", "A gives web up once it is back").await;
        until_exposing(&a, "web", &[], "A lists no web").await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(exposing(&services(&b).await, "web"), [], "B lists none");
    })
    .await
}

/// A member that was offline while a name was taken from it gives it up when it next reaches any
/// member that knows of the takeover, though the node that took the name is offline by then.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_was_offline_hears_of_a_takeover_from_any_member_that_knows_of_it() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        let c = TestNode::spawn().await;
        join(&b, &c).await;
        join(&a, &c).await;
        expose(&a, "web").await;
        until_exposing(&b, "web", &[a.id()], "B learns A's web").await;

        let a_stopped = a.stop().await;
        tick().await;
        expose(&b, "web").await;
        until_exposing(&c, "web", &[b.id()], "C learns B's web").await;
        let b_id = b.id();
        let _b_stopped = b.stop().await;
        let a = a_stopped.start().await;

        until_not_exposed_here(&a, "web", "A gives web up, told by C").await;
        until_exposing(&a, "web", &[b_id], "A lists B's web").await;
    })
    .await
}

/// A name a member on the previous release exposes is used only while no member on this release
/// exposes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_previous_release_members_name_is_used_only_while_no_newer_member_exposes_it() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        let old = node_with(|config| config.share_exposure_times = false).await;
        join(&b, &a).await;
        join(&old, &a).await;
        expose(&old, "web").await;
        until_exposing(&a, "web", &[old.id()], "A lists the old member's web").await;

        expose(&b, "web").await;
        for (node, what) in [(&a, "A"), (&b, "B")] {
            until_exposing(node, "web", &[b.id()], &format!("{what} lists B's web")).await;
        }
        assert_eq!(exposed_here(&old).await, ["web"], "the old member keeps it");

        unexpose(&b, "web").await;
        until_exposing(&a, "web", &[old.id()], "A lists the old member's web again").await;
    })
    .await
}

/// Several members on the previous release that expose the same name, and no newer one, are all
/// listed, as before.
#[tokio::test(flavor = "multi_thread")]
async fn previous_release_members_with_the_same_name_are_all_listed() {
    bounded(async {
        let a = TestNode::spawn().await;
        let first = node_with(|config| config.share_exposure_times = false).await;
        let second = node_with(|config| config.share_exposure_times = false).await;
        join(&first, &a).await;
        join(&second, &a).await;
        expose(&first, "web").await;
        expose(&second, "web").await;

        until_exposing(&a, "web", &[first.id(), second.id()], "A lists both").await;
    })
    .await
}
