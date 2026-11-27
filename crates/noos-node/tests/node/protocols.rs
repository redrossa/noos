//! Who may open a protocol on a node, and what a member may tell it.
//!
//! A joiner is not a member yet, so it has to reach the node it was invited to without
//! being one. Everything else a node answers over iroh must come from a member: an "X
//! joined" from a stranger would otherwise add whoever sent it to the network it was
//! talking about. So a node offers two protocols, and most of these tests dial both from
//! an endpoint that is not a member.

use std::time::{Duration, Instant};

use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{ConnectError, Connection, ConnectionError, PortmapperConfig, presets},
    protocol::{AcceptError, ProtocolHandler, Router},
};
use noos_node::{Config, NetworkId, NodeId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::common::{TestNode, bounded, issue, spawn_changing_config, temp_config};

/// The ALPN a joiner dials, spelled out here rather than read from the crate: it is the
/// name another implementation dials, so renaming it has to be a decision.
const JOIN_ALPN: &[u8] = b"noos/join/1";

/// The ALPN only a member of this node's network may dial.
const MEMBER_ALPN: &[u8] = b"noos/member/1";

/// An ALPN no noos node speaks.
const UNKNOWN_ALPN: &[u8] = b"noos/nope/1";

/// How long a node running in these tests may wait for one member to take an
/// announcement.
const ANNOUNCE_LIMIT: Duration = Duration::from_millis(200);

/// How long a node running in these tests may take over a join, which is its own
/// [`Config::join_limit`](noos_node::Config::join_limit) rather than a limit on one message.
const JOIN_LIMIT: Duration = Duration::from_millis(200);

/// The messages on the member protocol, spelled out here for the same reason: the order
/// of the variants is part of the encoding, so this is the wire format, not a copy of
/// the crate's types.
#[derive(Debug, Serialize, Deserialize)]
enum MemberWire {
    /// "This node is a member of our network now."
    Announce { member: EndpointAddr },
    /// "I stored it."
    Ack,
}

/// The messages on the join protocol, spelled out the same way.
#[derive(Debug, Serialize, Deserialize)]
enum JoinWire {
    /// What the dialler sends first: the secret its invite carried, and its own address.
    Offer {
        secret: [u8; 32],
        joiner: EndpointAddr,
    },
    /// The network the dialler is now in, and every member of it except the dialler.
    Accepted {
        network: [u8; 16],
        members: Vec<EndpointAddr>,
    },
    /// No network, and why.
    Rejected { reason: String },
}

/// A node lets a stranger dial `noos/join/1` and turns it away on `noos/member/1`, with
/// a reason the dialler can read.
#[tokio::test(flavor = "multi_thread")]
async fn only_members_may_open_the_member_protocol() {
    bounded(async {
        let node = TestNode::spawn().await;
        let stranger = Peer::bind().await;

        // The dial itself succeeds: the ALPN is offered, and who is calling is established
        // by the handshake, before any message is read.
        let connection = stranger
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a node offers the member protocol to anyone who asks");

        let reason = refusal(&connection).await;
        assert!(
            reason.contains("not a member"),
            "refused for a reason a stranger can act on, got {reason:?}"
        );

        stranger.close().await;
    })
    .await
}

/// A stranger that pushes an announcement anyway changes nothing: the node decides who
/// may talk to it before it reads a single byte of what they say.
#[tokio::test(flavor = "multi_thread")]
async fn an_announcement_from_a_stranger_changes_nothing() {
    bounded(async {
        let node = TestNode::spawn().await;
        let stranger = Peer::bind().await;
        let announced = Peer::bind().await;

        let connection = stranger
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a node offers the member protocol to anyone who asks");

        // The node has usually closed the connection by now, which is the same answer as
        // refusing the message. Either way the node never reads it.
        if let Ok((mut send, _recv)) = connection.open_bi().await {
            write_frame(
                &mut send,
                &MemberWire::Announce {
                    member: announced.addr(),
                },
            )
            .await
            .ok();
            let _ = send.finish();
        }
        let _ = refusal(&connection).await;

        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node still answers its own commands");
        assert!(network.members.is_empty(), "nothing was added: {network:?}");
        assert_eq!(network.network, None, "and no network was made");
        assert!(
            !node.config.network_path().exists(),
            "{} was not created",
            node.config.network_path().display()
        );

        stranger.close().await;
        announced.close().await;
    })
    .await
}

/// A member's announcement adds the node it names, to the node's memory and to its
/// record, before it answers the announcement.
#[tokio::test(flavor = "multi_thread")]
async fn an_announcement_from_a_member_adds_the_node_it_names() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, network_id, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;
        let joiner = Peer::bind().await;

        let connection = member
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a member of this node's network is let in");
        announce(&connection, &joiner.addr()).await;

        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node reports its network");

        assert_eq!(
            network.network,
            Some(network_id),
            "the announcement did not start a second network"
        );
        let members: Vec<NodeId> = network.members.iter().map(|member| member.node).collect();
        assert_eq!(members.len(), 2, "both members are listed: {network:?}");
        assert!(
            members.contains(&member.id()) && members.contains(&joiner.id()),
            "the announcer and the node it announced: {members:?}"
        );
        assert!(
            network
                .members
                .iter()
                .all(|member| member.connection.is_none()),
            "an announcement says who is a member, not who is reachable: {network:?}"
        );

        // The announcement is kept: a node that restarts still lists the node it was told
        // about.
        let record = std::fs::read_to_string(node.config.network_path())
            .expect("the announcement was written to the record");
        assert!(
            record.contains(&joiner.id().to_string()),
            "{} must name the announced node: {record}",
            node.config.network_path().display(),
        );

        member.close().await;
        joiner.close().await;
    })
    .await
}

/// A member list holds the *other* members, so an announcement naming this node itself
/// is dropped rather than making a node list itself as a member.
#[tokio::test(flavor = "multi_thread")]
async fn an_announcement_naming_this_node_is_dropped() {
    bounded(async {
        let member = Peer::bind().await;
        let (config, _network_id, dir) = seeded_config(&[member.addr()]);
        let node = TestNode::spawn_in(config, dir).await;

        let connection = member
            .dial(node.addr(), MEMBER_ALPN)
            .await
            .expect("a member of this node's network is let in");
        announce(&connection, &node.addr()).await;

        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node reports its network");
        let members: Vec<NodeId> = network.members.iter().map(|member| member.node).collect();
        assert_eq!(
            members,
            [member.id()],
            "the node still lists only the other member"
        );

        member.close().await;
    })
    .await
}

/// A joiner is not a member yet, so `noos/join/1` answers it without asking whether it
/// belongs: the only thing it checks is the code. A stranger holding a valid code is
/// admitted, and becomes a member.
#[tokio::test(flavor = "multi_thread")]
async fn the_join_protocol_does_not_ask_whether_the_dialler_is_a_member() {
    bounded(async {
        let node = TestNode::spawn().await;
        let stranger = Peer::bind().await;
        let invite = issue(&node).await;

        let answer = offer(&stranger, &node, *invite.secret(), stranger.addr()).await;

        let JoinWire::Accepted { network, members } = answer else {
            panic!("a stranger with a valid code was not admitted: {answer:?}");
        };

        let mut client = node.client().await;
        let own = client
            .network()
            .await
            .expect("the node reports its network");
        assert_eq!(
            own.network,
            Some(NetworkId::from_bytes(network)),
            "the node made a network out of the join"
        );
        assert_eq!(
            own.members.iter().map(|m| m.node).collect::<Vec<_>>(),
            vec![stranger.id()],
            "the dialler became a member: {own:?}"
        );

        // The answer carries the members the joiner never met, and the inviter itself, which
        // is the only one this node had.
        assert_eq!(
            members
                .iter()
                .map(|addr| NodeId::from(addr.id))
                .collect::<Vec<_>>(),
            vec![node.id()],
            "a node with no network answers with itself: {members:?}"
        );

        stranger.close().await;
    })
    .await
}

/// An offer has to name the node that is dialling, so that admitting a join cannot add a
/// node that never asked to be added.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_offer_naming_another_node_is_refused() {
    bounded(async {
        let node = TestNode::spawn().await;
        let dialler = Peer::bind().await;
        let named = Peer::bind().await;
        let invite = issue(&node).await;

        // A real code, presented by a node that is not the one it claims joined.
        let answer = offer(&dialler, &node, *invite.secret(), named.addr()).await;

        let JoinWire::Rejected { reason } = answer else {
            panic!("an offer naming someone else was accepted: {answer:?}");
        };
        assert_eq!(reason, "the offer does not name the node that is dialling");

        // The refusal happened before the code was touched, so the node it was meant for can
        // still be joined with it.
        assert!(
            node.node.holds_invite(invite.secret()),
            "a mismatched offer spent the code"
        );

        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node reports its network");
        assert_eq!(network.network, None, "and it added no member: {network:?}");

        let answer = offer(&named, &node, *invite.secret(), named.addr()).await;
        assert!(
            matches!(answer, JoinWire::Accepted { .. }),
            "the code the mismatched offer tried to use still works: {answer:?}"
        );

        dialler.close().await;
        named.close().await;
    })
    .await
}

/// A join is an offer or nothing: a node does not wait forever for one, and does not
/// answer a connection that never makes one.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_connection_that_offers_nothing_is_closed() {
    bounded(async {
        let node = TestNode::spawn().await;
        let stranger = Peer::bind().await;

        let connection = stranger
            .dial(node.addr(), JOIN_ALPN)
            .await
            .expect("a node offers the join protocol to anyone who asks");
        let (mut send, _recv) = connection
            .open_bi()
            .await
            .expect("open a stream to say nothing on");
        // Finished rather than dropped: the node sees a stream that ended with nothing on it,
        // which is what "no offer" means, rather than a stream it has to keep waiting for.
        send.finish().expect("finish the stream");

        let reason = refusal(&connection).await;
        assert!(
            reason.contains("offer"),
            "the node said {reason:?}, which does not say what it expected"
        );

        let mut client = node.client().await;
        let network = client
            .network()
            .await
            .expect("the node reports its network");
        assert_eq!(network.network, None, "{network:?}");

        stranger.close().await;
    })
    .await
}

/// A peer that dials the join protocol and then does nothing at all is dropped within the
/// node's own join limit, rather than holding a handler open until the transport gives up on
/// the connection.
///
/// The existing "offers nothing" test is a peer that hangs up, which the node can see. This
/// is the other one: a connection that stays open and never even opens a stream, which only
/// a limit of the node's own ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_that_never_offers_anything_is_dropped_within_the_limit() {
    bounded(async {
        let node = spawn_changing_config(|config| config.join_limit = JOIN_LIMIT).await;
        let stranger = Peer::bind().await;

        let connection = stranger
            .dial(node.addr(), JOIN_ALPN)
            .await
            .expect("a node offers the join protocol to anyone who asks");
        // And then nothing: no stream, no offer, no hang-up. The connection just sits
        // there, which is the shape of this test.

        let started = Instant::now();
        let reason = refusal(&connection).await;
        let took = started.elapsed();

        assert!(
            reason.contains("offer"),
            "the node said {reason:?}, which does not say what it expected",
        );
        assert!(
            took < Duration::from_secs(2),
            "the node dropped the connection after {took:?}, which is not its join limit of \
             {JOIN_LIMIT:?} but the transport running out on an idle connection",
        );

        stranger.close().await;
    })
    .await
}

/// The two ALPNs are the whole door: a node does not answer a protocol it did not
/// register, so the membership check is not the only thing keeping it private.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_does_not_answer_a_protocol_it_did_not_register() {
    bounded(async {
        let node = TestNode::spawn().await;
        let stranger = Peer::bind().await;

        let err = stranger
            .dial(node.addr(), UNKNOWN_ALPN)
            .await
            .expect_err("no node speaks noos/nope/1");
        assert!(
            err.to_string().contains("protocol"),
            "the dial fails because nothing served that ALPN, not for a reason of its own: {err}",
        );

        stranger.close().await;
    })
    .await
}

/// A member that answers the dial and then says nothing costs a join its announcement
/// limit, and no more than that.
///
/// This is the case a dial failure cannot stand in for: the connection opens, so nothing is
/// refused, and only the announcement's own limit ends the wait. S joins for real, so that
/// A holds it as a member, and its handler then takes the member protocol and keeps quiet.
///
/// The members that do answer are still told: one member that will not acknowledge is not
/// allowed to stop the rest of the network from learning about a join.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_never_answers_costs_only_the_announcement_limit() {
    bounded(async {
        let a = spawn_changing_config(|config| config.announce_timeout = ANNOUNCE_LIMIT).await;
        let b = TestNode::spawn().await;

        let invite_b = issue(&a).await;
        let mut client_b = b.client().await;
        client_b.join(&invite_b).await.expect("B joins A");

        // S is a member A can reach and cannot get an answer out of.
        let silent = Peer::bind_silent_member().await;
        let invite_s = issue(&a).await;
        let joined = offer(&silent, &a, *invite_s.secret(), silent.addr()).await;
        assert!(
            matches!(joined, JoinWire::Accepted { .. }),
            "S joined A's network: {joined:?}",
        );

        let c = TestNode::spawn().await;
        let invite_c = issue(&a).await;
        let mut client_c = c.client().await;

        let started = Instant::now();
        client_c.join(&invite_c).await.expect("C joins");
        let took = started.elapsed();

        assert!(
            took < Duration::from_secs(2),
            "A waited {took:?} to answer a join, with one member that never acknowledged and \
             an announcement limit of {ANNOUNCE_LIMIT:?}",
        );

        let network_b = client_b
            .network()
            .await
            .expect("B still answers its own commands");
        assert!(
            network_b.is_member(c.id()),
            "the member that did answer was told: {network_b:?}"
        );

        let mut client_a = a.client().await;
        let network_a = client_a.network().await.expect("network on A");
        assert!(network_a.is_member(c.id()), "A lists C: {network_a:?}");
        assert!(
            network_a.is_member(silent.id()),
            "and the member that never answered: {network_a:?}"
        );

        silent.close().await;
    })
    .await
}

// Helpers.

/// A bare iroh endpoint: no data directory, no network record, no local socket. This is
/// who a node has to decide about: someone with nothing but an identity.
#[derive(Debug)]
pub struct Peer {
    endpoint: Endpoint,
    /// A peer that speaks a protocol has one, and stopping it is what lets the peer stop.
    router: Option<Router>,
}

impl Peer {
    /// Bind one on a free local port, with no relays and no address lookup, as a node in
    /// [`noos_node::NetworkMode::LocalOnly`](noos_node::NetworkMode::LocalOnly) has.
    pub async fn bind() -> Peer {
        let endpoint = Endpoint::builder(presets::Minimal)
            .portmapper_config(PortmapperConfig::Disabled)
            .bind()
            .await
            .expect("bind a test peer");
        Peer {
            endpoint,
            router: None,
        }
    }

    /// Bind one that answers `noos/member/1` and then says nothing.
    ///
    /// This is a member that is running, reachable, and stuck: the dial to it succeeds, so
    /// nothing is refused, and the only thing that ends the wait is the limit on the
    /// announcement.
    pub async fn bind_silent_member() -> Peer {
        let endpoint = Endpoint::builder(presets::Minimal)
            .portmapper_config(PortmapperConfig::Disabled)
            .bind()
            .await
            .expect("bind a test peer");

        let router = Router::builder(endpoint.clone())
            .accept(MEMBER_ALPN, SilentMemberHandler)
            .spawn();

        Peer {
            endpoint,
            router: Some(router),
        }
    }

    /// This peer's node ID, which is what a node matches against its member list.
    pub fn id(&self) -> NodeId {
        self.endpoint.id().into()
    }

    /// Where to dial it.
    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// Dial `node` offering `alpn`. Failing here is a real answer: no node served that
    /// protocol.
    pub async fn dial(&self, node: EndpointAddr, alpn: &[u8]) -> Result<Connection, ConnectError> {
        self.endpoint.connect(node, alpn).await
    }

    /// Hang up one connection, leaving this peer running.
    pub async fn close_connection(&self, connection: &Connection) {
        connection.close(0u32.into(), b"done");
    }

    /// Stop it. A peer that is not closed keeps its port for the rest of the test run.
    pub async fn close(self) {
        if let Some(router) = self.router {
            let _ = router.shutdown().await;
        }
        self.endpoint.close().await;
    }
}

/// A member protocol handler that accepts and never answers.
#[derive(Debug, Clone)]
struct SilentMemberHandler;

impl ProtocolHandler for SilentMemberHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // Take the stream, say nothing, and hold the connection open until the other side
        // gives up: which is the point, because "not yet" has to look different from
        // "refused" for the limit to be what decides it.
        let _streams = connection.accept_bi().await?;
        let _ = connection.closed().await;
        Ok(())
    }
}

/// A data directory whose record already names `members`, so the node started in it is
/// already a member of a network with them.
///
/// The record on disk is what a node reads when it starts, so this is how a test makes a
/// node trust a peer without `join`, which is what would normally create a record.
fn seeded_config(members: &[EndpointAddr]) -> (Config, NetworkId, TempDir) {
    let (config, dir) = temp_config();
    std::fs::create_dir_all(&config.data_dir).expect("create the data directory");

    let network_id = NetworkId::generate();
    let addrs: Vec<String> = members
        .iter()
        .map(|addr| serde_json::to_string(addr).expect("encode a member address"))
        .collect();
    let record = format!(
        r#"{{"version": 1, "network": "{network_id}", "members": [{}]}}"#,
        addrs.join(", "),
    );

    std::fs::write(config.network_path(), record).expect("write the record");

    (config, network_id, dir)
}

/// Why a node closed a connection it refused, as the dialler is told it.
async fn refusal(connection: &Connection) -> String {
    match connection.closed().await {
        ConnectionError::ApplicationClosed(close) => {
            String::from_utf8_lossy(close.reason.as_ref()).into_owned()
        }
        other => panic!("closed with {other:?}, not an application close"),
    }
}

/// Offer `secret` on the join protocol, naming `joiner` as the node joining, and read
/// the answer. A node answers only after it has saved what the join changed, so the
/// answer alone is enough to know what the node did.
async fn offer(
    dialler: &Peer,
    node: &TestNode,
    secret: [u8; 32],
    joiner: EndpointAddr,
) -> JoinWire {
    let connection = dialler
        .dial(node.addr(), JOIN_ALPN)
        .await
        .expect("a node offers the join protocol to anyone who asks");

    let (mut send, mut recv) = connection.open_bi().await.expect("open a join stream");

    write_frame(&mut send, &JoinWire::Offer { secret, joiner })
        .await
        .expect("send an offer");
    send.finish().expect("finish the stream");

    let answer = read_frame(&mut recv).await;
    // Reading the answer first, then closing: a node keeps the connection open until the
    // dialler hangs up, because its own answer may still be on its way out.
    dialler.close_connection(&connection).await;

    answer
}

/// Announce `member` on an open member connection and wait for the answer, which is what
/// makes these tests deterministic: a node answers only after it has stored the
/// announcement.
async fn announce(connection: &Connection, member: &EndpointAddr) {
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .expect("a member may open a stream");

    write_frame(
        &mut send,
        &MemberWire::Announce {
            member: member.clone(),
        },
    )
    .await
    .expect("send an announcement");
    send.finish().expect("finish the stream");

    let reply = read_frame(&mut recv).await;
    assert!(
        matches!(reply, MemberWire::Ack),
        "the node answered {reply:?}, not an acknowledgement"
    );
}

/// Send one frame: the 4-byte big-endian length, then that many bytes of postcard.
async fn write_frame<W, M>(writer: &mut W, message: &M) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
    M: Serialize,
{
    let body = postcard::to_allocvec(message).expect("encode a message");
    let len = u32::try_from(body.len()).expect("a message fits a frame");

    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&body).await?;
    writer.flush().await
}

/// Read one frame, panicking on a frame that is not there or not the message expected.
async fn read_frame<R, M>(reader: &mut R) -> M
where
    R: AsyncRead + Unpin,
    M: DeserializeOwned,
{
    let mut len = [0u8; 4];
    reader
        .read_exact(&mut len)
        .await
        .expect("read a frame length");

    let len = u32::from_be_bytes(len) as usize;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await.expect("read a frame");

    postcard::from_bytes(&body).expect("decode a message")
}
