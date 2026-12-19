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
/// its clock. An exposed name's `port` is the `<PORT>` of the TCP address `node` exposed it at,
/// `tcp:<HOST>:<PORT>`, and is `None` for a Unix socket's path; an unexposed name has none. Never
/// the host or the path.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct EventWire {
    name: String,
    at: u64,
    node: [u8; 32],
    exposed: bool,
    port: Option<u16>,
}

/// An event on the wire.
fn event(name: &str, at: u64, node: NodeId, exposed: bool, port: Option<u16>) -> EventWire {
    EventWire {
        name: name.to_owned(),
        at,
        node: *iroh::EndpointId::from(node).as_bytes(),
        exposed,
        port,
    }
}

fn name(text: &str) -> SocketName {
    text.parse().expect("a valid name")
}

/// Expose `text` on `node`, at a TCP address nothing need listen on, whose port is 1.
async fn expose(node: &TestNode, text: &str) {
    expose_at(node, text, "tcp:127.0.0.1:1").await;
}

/// Expose `text` on `node` at the TCP address `address`, `tcp:<HOST>:<PORT>`.
async fn expose_at(node: &TestNode, text: &str, address: &str) {
    let address: TcpAddress = address.parse().expect("a TCP address");
    node.client()
        .await
        .expose_tcp(&name(text), &address)
        .await
        .expect("expose a name");
}

/// Expose `text` on `node` at the Unix socket path `path`. Nothing need be there.
#[cfg(unix)]
async fn expose_path(node: &TestNode, text: &str, path: &std::path::Path) {
    node.client()
        .await
        .expose(&name(text), path)
        .await
        .expect("expose a name at a path");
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
        .map_or_default(|service| service.nodes.clone())
}

/// The port `services` lists for `text`, and the nodes, or `None` when it doesn't list `text`.
fn listed_with_port(services: &[Service], text: &str) -> Option<(Option<u16>, Vec<NodeId>)> {
    services
        .iter()
        .find(|service| service.name.as_str() == text)
        .map(|service| (service.port, service.nodes.clone()))
}

/// Wait until `node` lists `text` with the port `port`, as exposed by exactly `expected`, in node
/// ID order, and fail with what it lists if that doesn't happen within [`SETTLE_TIMEOUT`].
async fn until_listed_with_port(
    node: &TestNode,
    text: &str,
    port: Option<u16>,
    expected: &[NodeId],
    what: &str,
) {
    let mut expected = expected.to_vec();
    expected.sort();
    let wanted = Some((port, expected));
    let deadline = std::time::Instant::now() + SETTLE_TIMEOUT;
    loop {
        let listed = services(node).await;
        if listed_with_port(&listed, text) == wanted {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: after {SETTLE_TIMEOUT:?} the node lists {listed:?}, not {text} with {wanted:?}",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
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
    .await;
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
        // And with no times, no ports: the member's `db` has none, this node's names have theirs.
        let ports: Vec<Option<u16>> = listed.iter().map(|service| service.port).collect();
        assert_eq!(ports, [Some(1), None, Some(1)], "{listed:?}");

        member.close().await;
    })
    .await;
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
                    event("api", 1_000, a.id(), true, Some(1)),
                    event("old", 1_000, a.id(), false, None),
                    event("web", 1_000, a.id(), true, Some(1)),
                ],
            })
        );
        connection.close(0u32.into(), b"done");

        member.close().await;
    })
    .await;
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
                events: vec![event("web", 2_000, member.id(), true, Some(8080))],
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
        assert_eq!(
            listed_with_port(&listed, "web"),
            Some((Some(8080), vec![member.id()])),
            "with the member's port: {listed:?}"
        );

        member.close().await;
    })
    .await;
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
    .await;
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
    .await;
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
    .await;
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
    .await;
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
    .await;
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
    .await;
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
    .await;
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
    .await;
}

/// A name a member on the previous release exposes is used only while no member on this release
/// exposes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_previous_release_members_name_is_used_only_while_no_newer_member_exposes_it() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        let old = node_with(|config| config.withhold(noos_node::Shared::ExposureTimes)).await;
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
    .await;
}

/// Several members on the previous release that expose the same name, and no newer one, are all
/// listed, as before.
#[tokio::test(flavor = "multi_thread")]
async fn previous_release_members_with_the_same_name_are_all_listed() {
    bounded(async {
        let a = TestNode::spawn().await;
        let first = node_with(|config| config.withhold(noos_node::Shared::ExposureTimes)).await;
        let second = node_with(|config| config.withhold(noos_node::Shared::ExposureTimes)).await;
        join(&first, &a).await;
        join(&second, &a).await;
        expose(&first, "web").await;
        expose(&second, "web").await;

        until_exposing(&a, "web", &[first.id(), second.id()], "A lists both").await;
    })
    .await;
}

/// A name exposed at a TCP address, `tcp:<HOST>:<PORT>`, has that `<PORT>` as its port, whatever
/// the host. One exposed at a Unix socket's path has none, even a path that looks like a TCP
/// address. Exposing a name again replaces its port along with its address.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_has_the_port_of_its_tcp_address_and_none_at_a_path() {
    bounded(async {
        let a = TestNode::spawn().await;
        expose_at(&a, "web", "tcp:127.0.0.1:6789").await;
        expose_at(&a, "api", "tcp:[::1]:443").await;
        expose_at(&a, "dev", "tcp:localhost:65535").await;
        expose_at(&a, "far", "tcp:203.0.113.77:1").await;

        let listed = services(&a).await;
        let ports: Vec<(&str, Option<u16>)> = listed
            .iter()
            .map(|service| (service.name.as_str(), service.port))
            .collect();
        assert_eq!(
            ports,
            [
                ("api", Some(443)),
                ("dev", Some(65535)),
                ("far", Some(1)),
                ("web", Some(6789)),
            ],
            "{listed:?}"
        );

        expose_at(&a, "web", "tcp:127.0.0.1:7000").await;
        let listed = services(&a).await;
        assert_eq!(
            listed_with_port(&listed, "web"),
            Some((Some(7000), vec![a.id()])),
            "exposed again: {listed:?}"
        );

        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().expect("a temp dir");
            expose_path(&a, "web", &dir.path().join("tcp:127.0.0.1:6000")).await;
            expose_path(&a, "db", &dir.path().join("db-5432.sock")).await;
            let listed = services(&a).await;
            assert_eq!(
                listed_with_port(&listed, "web"),
                Some((None, vec![a.id()])),
                "exposed again at a path: {listed:?}"
            );
            assert_eq!(
                listed_with_port(&listed, "db"),
                Some((None, vec![a.id()])),
                "{listed:?}"
            );

            expose_at(&a, "web", "tcp:127.0.0.1:8000").await;
            let listed = services(&a).await;
            assert_eq!(
                listed_with_port(&listed, "web"),
                Some((Some(8000), vec![a.id()])),
                "exposed at a TCP address again: {listed:?}"
            );
        }
    })
    .await;
}

/// Every member learns the port of each name another member exposes, and each change to it: a
/// name exposed again at another port, at a path, and taken over by a node with a port of its
/// own.
#[tokio::test(flavor = "multi_thread")]
async fn every_member_learns_each_names_port_and_each_change_to_it() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        let c = TestNode::spawn().await;
        join(&b, &a).await;
        join(&c, &a).await;

        expose_at(&a, "web", "tcp:127.0.0.1:6789").await;
        for (node, what) in [(&b, "B"), (&c, "C")] {
            until_listed_with_port(node, "web", Some(6789), &[a.id()], &format!("{what}: 6789"))
                .await;
        }

        expose_at(&a, "web", "tcp:[::1]:7000").await;
        for (node, what) in [(&b, "B"), (&c, "C")] {
            until_listed_with_port(node, "web", Some(7000), &[a.id()], &format!("{what}: 7000"))
                .await;
        }

        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().expect("a temp dir");
            expose_path(&a, "web", &dir.path().join("web-7001.sock")).await;
            for (node, what) in [(&b, "B"), (&c, "C")] {
                until_listed_with_port(node, "web", None, &[a.id()], &format!("{what}: a path"))
                    .await;
            }
        }

        expose_at(&b, "web", "tcp:localhost:9000").await;
        for (node, what) in [(&a, "A"), (&b, "B"), (&c, "C")] {
            until_listed_with_port(node, "web", Some(9000), &[b.id()], &format!("{what}: B's"))
                .await;
        }

        expose_at(&c, "api", "tcp:127.0.0.1:8443").await;
        for (node, what) in [(&a, "A"), (&b, "B")] {
            until_listed_with_port(
                node,
                "api",
                Some(8443),
                &[c.id()],
                &format!("{what}: C's api"),
            )
            .await;
        }
    })
    .await;
}

/// What a member is given for each name holds its port, and nothing else of where it is: the
/// answer is exactly the names and the events, each exposed name's with its port, and not the
/// host of a TCP address or a Unix socket's path.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_is_given_each_names_port_and_not_its_host_or_path() {
    bounded(async {
        let member = Peer::bind().await;
        let (mut config, network, dir) = seeded_config(&[member.addr()]);
        config.test_exposed_at = Some(1_000);
        let a = TestNode::spawn_in(config, dir).await;
        expose_at(&a, "web", "tcp:203.0.113.77:6789").await;
        expose_at(&a, "api", "tcp:[2001:db8::4d]:8443").await;
        expose_at(&a, "old", "tcp:198.51.100.9:22").await;
        unexpose(&a, "old").await;
        #[cfg(unix)]
        let place = tempfile::tempdir().expect("a temp dir");
        #[cfg(unix)]
        expose_path(&a, "db", &place.path().join("their-secret-place.sock")).await;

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

        let mut len = [0u8; 4];
        recv.read_exact(&mut len)
            .await
            .expect("read a frame length");
        let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
        recv.read_exact(&mut body).await.expect("read a frame");
        connection.close(0u32.into(), b"done");

        let (answer, rest): (ServicesWire, _) =
            postcard::take_from_bytes(&body).expect("decode the answer");
        let (times, rest): (TimesWire, _) =
            postcard::take_from_bytes(rest).expect("decode what follows it");
        assert!(rest.is_empty(), "nothing else in the frame: {rest:?}");

        let ServicesWire::Answer { names } = answer else {
            panic!("a member's names are answered with this node's");
        };
        let mut expected_names = vec!["api", "web"];
        let mut expected_events = vec![
            event("api", 1_000, a.id(), true, Some(8443)),
            event("old", 1_000, a.id(), false, None),
            event("web", 1_000, a.id(), true, Some(6789)),
        ];
        if cfg!(unix) {
            expected_names.insert(1, "db");
            expected_events.insert(1, event("db", 1_000, a.id(), true, None));
        }
        assert_eq!(names, expected_names);
        assert_eq!(
            times,
            TimesWire {
                events: expected_events
            }
        );

        for secret in [
            "203.0.113.77",
            "2001:db8",
            "198.51.100.9",
            "their-secret-place",
        ] {
            assert!(
                !body
                    .windows(secret.len())
                    .any(|bytes| bytes == secret.as_bytes()),
                "the answer holds {secret}"
            );
        }

        member.close().await;
    })
    .await;
}

/// A port a member gives for a name it exposes is listed with that name, and a name it exposes at
/// a path, with no port, is listed with none.
#[tokio::test(flavor = "multi_thread")]
async fn a_port_a_member_gives_is_listed_with_its_name() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network, dir) = seeded_config(&[member.addr()]);
        let a = TestNode::spawn_in(config, dir).await;

        let connection = member
            .dial(a.addr(), SERVICES_ALPN)
            .await
            .expect("a member may open the services protocol");
        let (mut send, mut recv) = connection.open_bi().await.expect("open a stream");
        write_frame_with(
            &mut send,
            &ServicesWire::Names {
                network: *network.as_bytes(),
                names: vec!["db".to_owned(), "web".to_owned()],
            },
            &TimesWire {
                events: vec![
                    event("db", 2_000, member.id(), true, None),
                    event("web", 2_000, member.id(), true, Some(6789)),
                ],
            },
        )
        .await;
        send.finish().expect("finish the stream");
        let _: ServicesWire = read_frame(&mut recv).await;
        connection.close(0u32.into(), b"done");

        until_listed_with_port(&a, "web", Some(6789), &[member.id()], "the member's web").await;
        let listed = services(&a).await;
        assert_eq!(
            listed_with_port(&listed, "db"),
            Some((None, vec![member.id()])),
            "{listed:?}"
        );

        member.close().await;
    })
    .await;
}

/// A member on the previous release gives its names without ports, so they are listed with none,
/// while a name a member on this release exposes is listed with its port, also one it takes from
/// the older member, until it unexposes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_previous_release_members_names_are_listed_without_ports() {
    bounded(async {
        let a = TestNode::spawn().await;
        let b = TestNode::spawn().await;
        let old = node_with(|config| config.withhold(noos_node::Shared::ExposureTimes)).await;
        join(&b, &a).await;
        join(&old, &a).await;
        expose_at(&old, "db", "tcp:127.0.0.1:5432").await;
        expose_at(&old, "web", "tcp:127.0.0.1:7001").await;
        for (node, what) in [(&a, "A"), (&b, "B")] {
            until_listed_with_port(node, "db", None, &[old.id()], &format!("{what}: old db")).await;
            until_listed_with_port(node, "web", None, &[old.id()], &format!("{what}: old web"))
                .await;
        }

        expose_at(&b, "web", "tcp:127.0.0.1:7002").await;
        for (node, what) in [(&a, "A"), (&b, "B")] {
            until_listed_with_port(
                node,
                "web",
                Some(7002),
                &[b.id()],
                &format!("{what}: B's web"),
            )
            .await;
        }
        let listed = services(&a).await;
        assert_eq!(
            listed_with_port(&listed, "db"),
            Some((None, vec![old.id()])),
            "{listed:?}"
        );

        unexpose(&b, "web").await;
        until_listed_with_port(
            &a,
            "web",
            None,
            &[old.id()],
            "A: the old member's web again",
        )
        .await;
    })
    .await;
}
