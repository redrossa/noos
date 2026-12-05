//! Names: how a node gives the names it exposes to its members, and to nobody else, on
//! `noos/services/1`, and what it reports of them.

use noos_node::{NodeId, Service, SocketName, TcpAddress};
use serde::{Deserialize, Serialize};

use crate::common::{TestNode, bounded, seeded_config};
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

        let listed = services(&a).await;
        assert_eq!(exposing(&listed, "db"), [member.id()], "{listed:?}");
        let mut web = vec![a.id(), member.id()];
        web.sort();
        assert_eq!(exposing(&listed, "web"), web, "{listed:?}");
        assert_eq!(exposing(&listed, "api"), [a.id()], "{listed:?}");
        let names: Vec<&str> = listed.iter().map(|service| service.name.as_str()).collect();
        assert_eq!(names, ["api", "db", "web"], "ordered by name");

        member.close().await;
    })
    .await
}
