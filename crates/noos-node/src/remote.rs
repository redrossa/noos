//! The protocols a node speaks to *other* nodes over iroh.
//!
//! The [local socket](crate::protocol) is between a node and the `noos` commands on its
//! own machine, where whoever connects is the node's own user. Here the caller has to be
//! established before anything is believed, because a node's membership is what it trusts:
//! anyone who could send "X joined" would add whoever they liked to the network they were
//! talking about.
//!
//! Two protocols, each naming its own version in its name so they can change apart:
//!
//! - `noos/join/1`, which anyone may open. A joiner is not a member yet, so membership
//!   cannot be what lets it in, and it is safe to open that to strangers because nothing
//!   in a join depends on the caller being trusted already: what a joiner has to present
//!   is the one-time secret the invite carried. `JoinHandler` believes one thing beyond
//!   the secret, and that is the identity the handshake gave it — see
//!   [who the offer is from](#who-the-offer-is-from) below.
//! - `noos/member/1`, for members only. [`MemberHandler`] settles membership before it
//!   reads a byte of a message, and closes the connection with a reason a stranger can
//!   act on when the dialler is not a member.
//!
//! # Who a connection is from
//!
//! iroh authenticates both ends of a connection: the node ID comes from the certificate
//! the peer presented during the handshake, verified against the ID the dial was made
//! to. So `Connection::remote_id` is who this connection *is*, not a claim the peer makes
//! once it is inside, which is what makes "is this a member?" a question answerable
//! before reading a message.
//!
//! # Who the offer is from
//!
//! The same rule settles the join protocol, where there is no membership to check yet: an
//! offer names the address to record for the joiner, and that address has to belong to the
//! node that is dialling. Without it, a node holding a code could enroll a different node
//! — one that never asked — and leave that node's address in the network as a member.
//!
//! # Telling the network about a join
//!
//! A joiner is told who its members are, but no one but the node that admitted it tells the
//! members about the joiner: a joiner reaches only the node that invited it, and has nothing
//! from the other members. So `JoinHandler` announces the joiner to every member it has, in
//! parallel, and answers the joiner only once each of those has acknowledged or run out of
//! time. A joiner told that a member is in its network therefore finds that member already
//! holding its address.
//!
//! A member that was not reached does not fail the join. Membership is stored rather than
//! observed, so that member is still a member and the joiner was still told about it, and
//! catching up is what exchanging member lists is for. What a member must not do is hold the
//! join up, which is what [`Config::announce_timeout`] is for.
//!
//! # How long a join may take
//!
//! A join is bounded by the node doing it, once, from the moment it starts: [`JoinBudget`]
//! covers getting an address the inviter can dial, dialling the inviter, and waiting for the
//! answer, so a node that is not there cannot make `noos join` wait for as long as iroh is
//! willing to keep dialling. What the node ran out of decides which failure it reports: no
//! connection at all is an unreachable node, a connection with no answer on it is a timeout.
//!
//! The node answers its own commands before its budget runs out, because the client allows a
//! join longer than the node does ([`JOIN_REQUEST_TIMEOUT`]): the failure a person reads
//! therefore names the thing that actually gave up, rather than a CLI reporting a failed join
//! while its own node goes on and finishes it.
//!
//! # How long a ping may take
//!
//! A ping is the other request that dials a member, and it is bounded the same way — one limit
//! over the dial and the exchange together ([`MemberHandler::ping`]) — because the two ways a member
//! fails to answer have to look different from each other: a member this node cannot connect to
//! is unreachable, and a member that took the connection and said nothing on it is a timeout.
//! A member that says it does not list this node is neither, and the reason it closes the
//! connection with is what makes that distinguishable from a connection that fell over.
//!
//! # The connection a ping travels on
//!
//! A member reached once is reached again on the same connection: [`Connections`] holds what a dial
//! made, in both directions, and reuses it for later pings and announcements until it goes unused.
//! That is what makes a link reportable at all — a route is only something a live connection can
//! say — and it is why `noos net` after a `noos ping` still says the member is connected. See
//! [`Config::idle_limit`] for how long one lasts.
//!
//! [`Config::announce_timeout`]: crate::Config::announce_timeout
//! [`Config::idle_limit`]: crate::Config::idle_limit
//! [`JOIN_REQUEST_TIMEOUT`]: crate::JOIN_REQUEST_TIMEOUT
//!
//! [`Connection::remote_id`]: iroh::endpoint::Connection::remote_id

use std::sync::Arc;
use std::time::Duration;

use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{Connection, ConnectionError, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use rand::Rng;
use serde::{Deserialize, Serialize};
use tokio::{
    task::JoinSet,
    time::{Instant, timeout_at},
};

use crate::{
    Error, Invite, NetworkId, NodeId, Pong, Result, connections::Connections, frame,
    invite::InviteSlot, network_store::NetworkStore, protocol::Failure,
};

/// The ALPN a joiner dials the node it was invited to.
///
/// Its version is in the name: a join protocol that changes shape is `noos/join/2`, and a
/// node that does not speak it simply does not answer that dial.
pub(crate) const JOIN_ALPN: &[u8] = b"noos/join/1";

/// The ALPN members dial each other on.
pub(crate) const MEMBER_ALPN: &[u8] = b"noos/member/1";

/// How many bytes a ping nonce is.
///
/// Part of the wire format, like the order of the message variants: a node and a member have
/// to agree on how long the thing a pong carries back is.
pub(crate) const PING_NONCE_LEN: usize = 16;

/// Why a node closed a `noos/member/1` connection: the dialler is not a member of its
/// network.
///
/// Application codes, not QUIC transport codes: they mean something about noos, and a
/// dialler that was refused can tell this apart from a connection that fell over.
const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// Why a node closed a `noos/join/1` connection that never made an offer: there was no
/// join in it to answer.
const CLOSE_NO_OFFER: VarInt = VarInt::from_u32(2);

/// The reason sent with [`CLOSE_NOT_MEMBER`].
const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// The reason sent with [`CLOSE_NO_OFFER`].
const NO_OFFER_REASON: &[u8] = b"a join starts with an offer";

/// What every refused join says about the code.
///
/// The same words whether the secret was never issued, already used, replaced by a newer
/// invite, or too old: telling a joiner *which* of those it was would tell a stranger
/// whether the code they are guessing with nearly worked.
const BAD_CODE_REASON: &str = "invalid or expired code";

/// What a join is refused for when the offer names a node other than the one dialling.
const NOT_THE_DIALLER_REASON: &str = "the offer does not name the node that is dialling";

/// A message on `noos/member/1`.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum MemberMessage {
    /// "This node is a member of our network now."
    ///
    /// What a member sends to the other members after a join, so a member that was
    /// offline learns about the new one. The address travels with the ID because there is
    /// often no lookup service to ask for it afterwards.
    Announce {
        /// The announced member: its node ID, and the addresses it can be dialled on.
        member: EndpointAddr,
    },
    /// "I stored it."
    ///
    /// Sent back on the stream that carried an [`Announce`](MemberMessage::Announce),
    /// after the announcement is in the record. A member telling the network about a join
    /// therefore knows which members took it, rather than only which ones answered.
    Ack,
    /// "Are you there? Answer with this nonce."
    ///
    /// What a node sends a member to find out whether it is reachable at all, and over what
    /// link. The nonce is random, and [`Pong`](MemberMessage::Pong)`s` whole job is to send it
    /// back: without it, whatever was left on a connection would count as an answer to this
    /// question.
    Ping {
        /// The bytes the answer has to carry back unchanged.
        nonce: [u8; PING_NONCE_LEN],
    },
    /// "I am, and I am answering *that* ping."
    ///
    /// A pong for any other nonce is not an answer, and a node does not treat it as one: the
    /// nonce is what makes "this member answered" a fact about the ping that was sent rather
    /// than a guess from a message that happened to arrive.
    Pong {
        /// The nonce from the ping this answers.
        nonce: [u8; PING_NONCE_LEN],
    },
}

/// A message on `noos/join/1`.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum JoinMessage {
    /// What the joiner sends first: the secret its invite carried, and its own address.
    ///
    /// The address travels because it is what the other members will dial this node on:
    /// there is often no service to look an address up afterwards.
    Offer {
        /// The secret from the invite, presented as it was issued.
        secret: [u8; Invite::SECRET_LEN],
        /// The joiner as it advertises itself, which has to be the node that is dialling.
        joiner: EndpointAddr,
    },
    /// The network the joiner is now in, and who is in it with it.
    ///
    /// Every member except the joiner, the inviter included: it is the one member this
    /// joiner can certainly dial today, and it is not in the inviter's own member list,
    /// which holds only the other members.
    Accepted {
        /// The network, as its exact bytes.
        network: [u8; NetworkId::LEN],
        /// The other members, each with the addresses its inviter knew it on.
        members: Vec<EndpointAddr>,
    },
    /// No network, and why.
    Rejected {
        /// What was refused, which never says which thing was wrong with a code.
        reason: String,
    },
}

/// How long one join may take, and when that runs out.
///
/// Started once, when a node begins a join, and shared by every step of it: one limit on the
/// join, rather than a limit on each of its waits. A join whose dial used the whole budget
/// has still run out, and is reported as what it was — connected, and answered nothing.
///
/// [`Instant`] is tokio's, so a budget can only be started from inside a runtime, which is
/// where a join happens.
#[derive(Debug, Clone, Copy)]
pub(crate) struct JoinBudget {
    /// What this node allows a join to take, which is also what it reports when it gives up.
    limit: Duration,
    /// When this join began.
    started: Instant,
}

impl JoinBudget {
    /// Start a join's budget, now.
    pub(crate) fn start(limit: Duration) -> Self {
        Self {
            limit,
            started: Instant::now(),
        }
    }

    /// When this join has to be answered, one way or the other.
    pub(crate) fn deadline(&self) -> Instant {
        self.started + self.limit
    }

    /// How long this node allowed the join.
    pub(crate) fn limit(&self) -> Duration {
        self.limit
    }

    /// What to say about a join that ran out before it had a connection.
    pub(crate) fn exhausted(&self) -> String {
        format!(
            "no connection to the node the invite names within {:?}",
            self.limit
        )
    }
}

/// `noos/join/1`: open to anyone, because a joiner is not a member yet.
#[derive(Debug, Clone)]
pub(crate) struct JoinHandler {
    /// What this node's network is, shared with the local socket server and the member
    /// protocol, so a join and an announcement change one record.
    store: Arc<NetworkStore>,
    /// The one code this node may still accept. A join is decided on it and on nothing
    /// else.
    invites: Arc<InviteSlot>,
    /// This node, for its own address in the answer: a node lists only the other members,
    /// while being a member of its own network.
    endpoint: Endpoint,
    /// How long one member is waited for when it is told about a join.
    announce_timeout: Duration,
    /// How long this node allows a join to take, which is also how long it waits for a
    /// dialler to make one: an offer has to arrive inside the join it is the start of.
    join_limit: Duration,
    /// The member protocol, used from this side: telling the network about a join dials members,
    /// and a member already dialled for a ping is dialled once, not twice.
    member: MemberHandler,
}

impl JoinHandler {
    pub(crate) fn new(
        store: Arc<NetworkStore>,
        invites: Arc<InviteSlot>,
        endpoint: Endpoint,
        announce_timeout: Duration,
        join_limit: Duration,
        member: MemberHandler,
    ) -> Self {
        Self {
            store,
            invites,
            endpoint,
            announce_timeout,
            join_limit,
            member,
        }
    }

    /// Decide one offer and answer it.
    ///
    /// The offer is checked against the dialler before the code is touched, so an offer
    /// naming someone else cannot spend a code meant for the node it named.
    async fn admit(
        &self,
        dialler: NodeId,
        secret: [u8; Invite::SECRET_LEN],
        joiner: EndpointAddr,
    ) -> JoinMessage {
        if NodeId::from(joiner.id) != dialler {
            return JoinMessage::Rejected {
                reason: NOT_THE_DIALLER_REASON.to_string(),
            };
        }

        if !self.invites.redeem(&secret) {
            return JoinMessage::Rejected {
                reason: BAD_CODE_REASON.to_string(),
            };
        }

        let (network, others) = match self.store.accept_join(joiner.clone()) {
            Ok(accepted) => accepted,
            // Nothing was saved, so nothing is claimed: a node that cannot write its
            // record refuses the join rather than admitting a member it would forget at
            // the next restart.
            Err(err) => {
                return JoinMessage::Rejected {
                    reason: format!("this node could not record the join: {err}"),
                };
            }
        };

        // Before the answer, so that the members named in it already hold the joiner's
        // address: a joiner told its network is whole should not find the first thing it
        // tries is a member that has never heard of it.
        self.announce(&joiner, &others).await;

        let mut members = others;
        members.push(self.endpoint.addr());

        JoinMessage::Accepted {
            network: *network.as_bytes(),
            members,
        }
    }

    /// Tell every node in `members` that `joiner` is a member now, finishing only once each
    /// of them has answered or run out of time.
    ///
    /// In parallel: a member is waited for `announce_timeout` and those waits overlap, so ten
    /// unreachable members cost one timeout rather than ten, and a join does not get slower
    /// as a network gets bigger.
    async fn announce(&self, joiner: &EndpointAddr, members: &[EndpointAddr]) {
        let mut waiting = JoinSet::new();

        for target in members {
            let member = self.member.clone();
            let endpoint = self.endpoint.clone();
            let target = target.clone();
            let joiner = joiner.clone();
            let within = self.announce_timeout;

            waiting
                .spawn(async move { member.announce(&endpoint, &target, &joiner, within).await });
        }

        while let Some(done) = waiting.join_next().await {
            match done {
                Ok(Ok(())) => {}
                // Which members took an announcement is not reported to anyone yet: nothing
                // acts on it, because a member told nothing is caught by the member lists
                // being exchanged, which has to work regardless. A *panic* is not an
                // announcement that failed, and swallowing one here would turn a node that
                // broke into a join that reported success.
                Ok(Err(_)) => {}
                Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
                Err(_) => {}
            }
        }
    }
}

impl ProtocolHandler for JoinHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // The dialler, from the handshake: what the offer is checked against.
        let dialler = NodeId::from(connection.remote_id());

        // A join is an offer, so everything that has to happen before one is known is
        // waited for only inside this node's allowance for a join. Both halves of it are
        // bounded, because both are ways to hold this handler open without making a join:
        // a connection on `noos/join/1` that opens no stream at all, and a stream that never
        // carries an offer.
        let budget = JoinBudget::start(self.join_limit);

        let streams = match timeout_at(budget.deadline(), connection.accept_bi()).await {
            Ok(Ok(streams)) => streams,
            // The peer hung up or broke the stream, or this node ran out of the time it
            // allows a join before a stream appeared: all three are a connection with no
            // join in it.
            Ok(Err(_)) | Err(_) => {
                connection.close(CLOSE_NO_OFFER, NO_OFFER_REASON);
                return Ok(());
            }
        };
        let (mut send, mut recv) = streams;

        let offer = match timeout_at(budget.deadline(), frame::recv(&mut recv)).await {
            Err(_expired) => None,
            Ok(Ok(Some(JoinMessage::Offer { secret, joiner }))) => Some((secret, joiner)),
            // A connection that hung up, or said something other than an offer, has no
            // join in it. A frame this protocol cannot read is the same answer.
            Ok(_) => None,
        };

        let Some((secret, joiner)) = offer else {
            connection.close(CLOSE_NO_OFFER, NO_OFFER_REASON);
            return Ok(());
        };

        let answer = self.admit(dialler, secret, joiner).await;

        frame::send(&mut send, &answer)
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;

        // Stay on the connection until the joiner hangs up, for the same reason the member
        // handler does: returning here drops this node's last clone of it, and a connection
        // closed while its own answer is still buffered can lose that answer, which would
        // leave a joiner that was accepted unable to tell that it was.
        let _ = connection.closed().await;

        Ok(())
    }
}

/// Join the network `inviter` issued `secret` for, on behalf of this node.
///
/// `joiner` is what this node advertises right now, and it is what the inviter records
/// for it. On acceptance the network and the members the inviter listed are in this
/// node's record before this returns, so a node that reports a network has the file that
/// says so.
///
/// Two refusals are local, and nobody is dialled for either: this node is already in a
/// network, or the invite is one this node issued.
///
/// A join the inviter accepted but this node could not finish — the answer never arrived,
/// or it arrived and the record did not take it — leaves this node in no network while the
/// inviter holds it as a member. That is recoverable: the inviter answers a new code the
/// same way, and a member already in its record is not listed twice.
///
/// The whole join is bounded by `budget`, which is why a node that is simply not there is
/// reported as [`Failure::Unreachable`] rather than as a long wait: see [`JoinBudget`].
pub(crate) async fn offer_join(
    endpoint: &Endpoint,
    store: &NetworkStore,
    joiner: EndpointAddr,
    inviter: &EndpointAddr,
    secret: &[u8],
    budget: &JoinBudget,
) -> Result<(), Failure> {
    let inviter_id = *inviter.id.as_bytes();

    // A node is in one network, and finding that out is worth nothing to a joiner who
    // dialled first: the inviter's answer would be a network this node then had to refuse.
    if let Some(network) = store.network_id() {
        return Err(Failure::AlreadyInNetwork {
            network: *network.as_bytes(),
        });
    }

    // An invite is for another node to use. Joining one's own would list this node as a
    // member of its own network, which no member list says.
    if NodeId::from(inviter.id) == NodeId::from(endpoint.id()) {
        return Err(Failure::Rejected {
            node: inviter_id,
            reason: "this node issued that invite".to_string(),
        });
    }

    let secret: [u8; Invite::SECRET_LEN] = secret.try_into().map_err(|_| {
        io_failure_str(&format!(
            "a {} byte secret is not an invite secret",
            secret.len()
        ))
    })?;

    // Nothing being there to answer a dial is not a refusal, and iroh is willing to keep
    // dialling far longer than anybody should wait for a join, so the dial is waited for
    // only until this join's budget runs out. That is what makes "that node is not running"
    // an unreachable node rather than a timeout after half a minute.
    let dialled = timeout_at(
        budget.deadline(),
        endpoint.connect(inviter.clone(), JOIN_ALPN),
    )
    .await;

    let connection = match dialled {
        Err(_expired) => {
            return Err(Failure::Unreachable {
                node: inviter_id,
                reason: budget.exhausted(),
            });
        }
        Ok(Err(err)) => {
            return Err(Failure::Unreachable {
                node: inviter_id,
                reason: err.to_string(),
            });
        }
        Ok(Ok(connection)) => connection,
    };

    // There is a connection now, so anything left to wait for is an inviter that took the
    // offer and answered nothing on it, which is a timeout rather than an unreachable node.
    let answered = timeout_at(
        budget.deadline(),
        offer_on(connection, joiner, secret, store, inviter_id),
    )
    .await;

    match answered {
        Err(_expired) => Err(Failure::Timeout {
            after: budget.limit(),
        }),
        Ok(outcome) => outcome,
    }
}

/// Present the offer on a connection to the inviter and record what its answer says.
///
/// The answer is read before this returns, which is also what drops the connection and so
/// lets the inviter's handler finish waiting for the hang-up.
async fn offer_on(
    connection: Connection,
    joiner: EndpointAddr,
    secret: [u8; Invite::SECRET_LEN],
    store: &NetworkStore,
    inviter_id: [u8; 32],
) -> Result<(), Failure> {
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .map_err(|err| io_failure_str(&format!("opening a join stream: {err}")))?;

    frame::send(&mut send, &JoinMessage::Offer { secret, joiner })
        .await
        .map_err(io_failure_from)?;
    send.finish()
        .map_err(|err| io_failure_str(&format!("finishing the join stream: {err}")))?;

    match frame::recv(&mut recv).await.map_err(io_failure_from)? {
        Some(JoinMessage::Accepted { network, members }) => {
            match store.record_join(NetworkId::from_bytes(network), &members) {
                Ok(()) => Ok(()),
                // Two joins landing at once can disagree about which network this node is
                // in. The record already holding one is reported as the refusal it is,
                // rather than as a failure to write.
                Err(Error::AlreadyInNetwork { network }) => Err(Failure::AlreadyInNetwork {
                    network: *network.as_bytes(),
                }),
                Err(err) => Err(io_failure_from(err)),
            }
        }
        Some(JoinMessage::Rejected { reason }) => Err(Failure::Rejected {
            node: inviter_id,
            reason,
        }),
        // An inviter that sent an offer back, or nothing at all, never answered the join.
        Some(JoinMessage::Offer { .. }) => Err(Failure::Unreachable {
            node: inviter_id,
            reason: "the node answered a join with another join".to_string(),
        }),
        None => Err(Failure::Unreachable {
            node: inviter_id,
            reason: "the node closed the connection without answering".to_string(),
        }),
    }
}

/// Why one member could not be told about a join.
///
/// It names the two ways that happens and nothing more, because nothing reports it yet: the
/// member-list sync has to cope with a member that was told nothing either way.
pub(crate) enum AnnounceError {
    /// The member could not be dialled, or dropped the connection before answering.
    Unreachable,
    /// The member answered something other than an acknowledgement, so it did not store the
    /// announcement.
    NotStored,
}

/// `noos/member/1`: members of this node's network only.
///
/// One handler per node, used in both directions. It answers the members that dial this node, and
/// it is what dials the members this node reaches out to. That split is not tidiness: a connection
/// can be used from either end, and the end that dialled it has to be reading it, because streams
/// that arrive on a connection nobody calls `accept_bi` on are streams nobody answers.
#[derive(Debug, Clone)]
pub(crate) struct MemberHandler {
    /// What this node's network is, shared with the local socket server, so membership
    /// has one copy per node no matter which protocol changed it.
    store: Arc<NetworkStore>,
    /// What this node is, so that an announcement naming it does not make it a member of
    /// its own network.
    this_node: NodeId,
    /// The connections this node holds to its members: a member dialled once is dialled once, and
    /// what a member's link reports is what this record holds.
    connections: Connections,
}

impl MemberHandler {
    pub(crate) fn new(
        store: Arc<NetworkStore>,
        this_node: NodeId,
        connections: Connections,
    ) -> Self {
        Self {
            store,
            this_node,
            connections,
        }
    }

    /// Ask one member whether it is there, and time the answer.
    ///
    /// `member` is the address this node's record holds for it: a ping is dialled from the record,
    /// which is the only way this node can reach a member it never met. If this node already holds
    /// a connection to that member, the ping travels on it and nothing is dialled.
    ///
    /// The connection, the ping and the answer share one `limit`, so a member that is gone and a
    /// member that is stuck both end here rather than whenever iroh gives up on a connection. What
    /// the limit ran out on is what gets reported:
    ///
    /// - no connection: [`Failure::Unreachable`], because the address this node had for that member
    ///   got no answer;
    /// - a connection with no answer on it: [`Failure::Timeout`] carrying `limit`, so the command
    ///   hears how long this node waited;
    /// - a member that closed the connection because it does not list this node:
    ///   [`Failure::Rejected`], carrying what that member said — see [`no_answer`].
    ///
    /// A use that produced no answer takes that connection out of the record: what this node
    /// reports afterwards is a link that is there, not one that once was.
    ///
    /// The [`Pong`] this returns carries the round-trip time and the link the answer arrived over,
    /// neither of which anything but a live connection can say.
    pub(crate) async fn ping(
        &self,
        endpoint: &Endpoint,
        member: &EndpointAddr,
        limit: Duration,
    ) -> Result<Pong, Failure> {
        let node = NodeId::from(member.id);
        let node_id = *member.id.as_bytes();
        let deadline = Instant::now() + limit;

        let connection = self.connection(endpoint, member, limit).await?;

        // There is a connection now, so what is left to wait for is a member that took the ping and
        // answered nothing on it, which is a timeout rather than a node that is not there.
        let timed = timeout_at(deadline, ping_on(&connection, node_id, limit)).await;
        let answered = match timed {
            Err(_expired) => Err(Failure::Timeout { after: limit }),
            Ok(outcome) => outcome,
        };

        if answered.is_err() {
            self.connections.forget(node);
        }

        let rtt = answered?;
        let route = self
            .connections
            .used(node, &connection)
            .ok_or_else(|| io_failure_str("the connection to this member reported no path"))?;

        Ok(Pong { rtt, route })
    }

    /// Tell one member about a new one, finishing once it has acknowledged or run out of time.
    ///
    /// The limit covers the connection as well as the answer: a member that is gone makes the dial
    /// itself wait, and that is the wait a join must not inherit. An announcement nobody answered
    /// takes that connection out of the record too, so a member this node could not talk to is not
    /// left looking connected.
    pub(crate) async fn announce(
        &self,
        endpoint: &Endpoint,
        member: &EndpointAddr,
        joiner: &EndpointAddr,
        within: Duration,
    ) -> Result<(), AnnounceError> {
        let node = NodeId::from(member.id);

        let timed = tokio::time::timeout(within, self.tell(endpoint, member, joiner, within)).await;
        let outcome = match timed {
            Err(_expired) => Err(AnnounceError::Unreachable),
            Ok(outcome) => outcome,
        };

        if outcome.is_err() {
            self.connections.forget(node);
        }

        outcome
    }

    /// Reach `member`, announce `joiner` to it, and wait until it says it stored that
    /// announcement.
    ///
    /// Waiting for the acknowledgement is what makes an announcement observable rather than
    /// fire-and-forget: a member that answered has the new member in its record already.
    async fn tell(
        &self,
        endpoint: &Endpoint,
        member: &EndpointAddr,
        joiner: &EndpointAddr,
        within: Duration,
    ) -> Result<(), AnnounceError> {
        // A fresh dial gets the same allowance as the whole announcement: a connection that is not
        // there within it is the member being unreachable either way.
        let connection = self
            .connection(endpoint, member, within)
            .await
            .map_err(|_| AnnounceError::Unreachable)?;

        let (mut send, mut recv) = connection
            .open_bi()
            .await
            .map_err(|_| AnnounceError::Unreachable)?;

        let announcement = MemberMessage::Announce {
            member: joiner.clone(),
        };
        frame::send(&mut send, &announcement)
            .await
            .map_err(|_| AnnounceError::Unreachable)?;
        send.finish().map_err(|_| AnnounceError::Unreachable)?;

        let answer = frame::recv(&mut recv)
            .await
            .map_err(|_| AnnounceError::Unreachable)?;

        match answer {
            Some(MemberMessage::Ack) => Ok(()),
            // Anything else, including a ping of its own, is not an acknowledgement: this node has
            // no reason to believe the announcement was stored.
            Some(MemberMessage::Announce { .. })
            | Some(MemberMessage::Ping { .. })
            | Some(MemberMessage::Pong { .. })
            | None => Err(AnnounceError::NotStored),
        }
    }

    /// A live connection to `member`: the one this node already holds for it, or a fresh dial.
    ///
    /// Reuse is the point. Dialling is the half of reaching a member that can wait far longer than
    /// anybody should, and a member that is pinged and announced to inside the same minute is one
    /// dial away, not two. `limit` bounds the dial that reuse did not avoid, because whether a dial
    /// produced a connection at all is what separates an unreachable member from a connected one
    /// that is not answering.
    ///
    /// A connection this node dialled is read the same way as one a member dialled to it, and that
    /// is not optional: the member on the other end may reach this node on the connection it was
    /// dialled on, and a connection nobody is accepting streams on leaves that member's requests
    /// unanswered. Nothing re-checks membership here, because the dial was made to a node ID this
    /// node's record already names and iroh verified that ID in the handshake.
    async fn connection(
        &self,
        endpoint: &Endpoint,
        member: &EndpointAddr,
        limit: Duration,
    ) -> Result<Connection, Failure> {
        let node = NodeId::from(member.id);

        if let Some(held) = self.connections.reuse(node) {
            return Ok(held);
        }

        // Nothing being there to answer a dial is not a refusal, and iroh is willing to keep
        // dialling far longer than anybody should wait for a command, so a dial is waited for only
        // up to `limit`.
        let dialled =
            tokio::time::timeout(limit, endpoint.connect(member.clone(), MEMBER_ALPN)).await;

        let connection = match dialled {
            // Nothing answered the address this node had for that member, which is the one thing a
            // stored address can be wrong about.
            Err(_expired) => {
                return Err(Failure::Unreachable {
                    node: *member.id.as_bytes(),
                    reason: format!("no connection to this member within {limit:?}"),
                });
            }
            Ok(Err(err)) => {
                return Err(Failure::Unreachable {
                    node: *member.id.as_bytes(),
                    reason: err.to_string(),
                });
            }
            Ok(Ok(connection)) => connection,
        };

        self.connections.hold(node, &connection);

        // This end dialled the connection, so nothing else is reading it. Give it a reader for as
        // long as it lives, which is what lets the member ping and announce back over it.
        let me = self.clone();
        let inbound = connection.clone();
        tokio::spawn(async move {
            let _ = me.serve(inbound).await;
        });

        Ok(connection)
    }

    /// Read what a member sends on a connection, for as long as that connection lives.
    async fn serve(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        // One stream after another, for as long as this connection lives. A member that holds a
        // connection uses it again rather than dialling a new one, and a handler that stopped
        // reading would leave that member holding a connection this node no longer listens to.
        loop {
            let Ok((mut send, mut recv)) = connection.accept_bi().await else {
                // The member hung up, or this node hung up on it once its idle window ran out.
                break;
            };

            // One message after another on the same stream: a member with several to tell
            // does not need a connection each.
            loop {
                let Some(message) = frame::recv(&mut recv)
                    .await
                    .map_err(AcceptError::from_err)?
                else {
                    // The member finished its side of the stream.
                    break;
                };

                // Whatever arrives is a use of this connection, which is what moves its idle window
                // on: a member this node is still hearing from is a member this node keeps.
                self.connections.used(remote, &connection);

                match message {
                    MemberMessage::Announce { member } => {
                        // A member list holds the *other* members, so an announcement naming
                        // this node is answered and dropped rather than stored.
                        if NodeId::from(member.id) != self.this_node {
                            // Written to the record before this arm goes any further.
                            self.store
                                .add_member(member)
                                .map_err(AcceptError::from_err)?;
                        }

                        // Only now: an `Ack` means the record already names the node.
                        frame::send(&mut send, &MemberMessage::Ack)
                            .await
                            .map_err(AcceptError::from_err)?;
                    }
                    // An answer to an announcement this node never sent, or to a ping it never
                    // asked: there is nothing to do with it, and nothing to believe.
                    MemberMessage::Ack | MemberMessage::Pong { .. } => (),
                    // A member asking whether this node is there. The answer is the nonce and
                    // nothing else: the pinger is the one measuring a round trip, and this node has
                    // no more to say about membership than that it answered.
                    MemberMessage::Ping { nonce } => {
                        frame::send(&mut send, &MemberMessage::Pong { nonce })
                            .await
                            .map_err(AcceptError::from_err)?;
                    }
                }
            }

            send.finish()?;
        }

        Ok(())
    }
}

impl ProtocolHandler for MemberHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // Membership first, before anything is read: this is the whole reason there are
        // two protocols rather than one.
        let remote = NodeId::from(connection.remote_id());

        if !self.store.is_member(remote) {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        }

        // From here this node holds a connection to a member, which is what that member's link
        // reports, so it is recorded before a single byte of what they say is read.
        self.connections.hold(remote, &connection);

        self.serve(connection).await
    }
}

/// Send the ping on a connection to a member and wait for the answer it asked for.
///
/// The round-trip time is measured here, around the two frames on this connection: it includes
/// the other node's handling time, and it says nothing about the socket hop the request came in
/// over.
async fn ping_on(
    connection: &Connection,
    node: [u8; 32],
    limit: Duration,
) -> Result<Duration, Failure> {
    let nonce = random_nonce();

    let (mut send, mut recv) = match connection.open_bi().await {
        Ok(streams) => streams,
        // A member refuses this node by closing the connection, which is something opening a
        // stream can fail on before anything was sent.
        Err(_) => return Err(no_answer(connection, node, limit)),
    };

    if frame::send(&mut send, &MemberMessage::Ping { nonce })
        .await
        .is_err()
    {
        return Err(no_answer(connection, node, limit));
    }
    if send.finish().is_err() {
        return Err(no_answer(connection, node, limit));
    }

    let started = Instant::now();
    let answer = match frame::recv(&mut recv).await {
        Ok(answer) => answer,
        Err(_) => return Err(no_answer(connection, node, limit)),
    };
    let rtt = started.elapsed();

    match answer {
        Some(MemberMessage::Pong { nonce: echoed }) if echoed == nonce => Ok(rtt),
        // An answer to a different question is not an answer to this one. Counting it as one
        // would make a link out of whatever happened to be on the connection.
        Some(MemberMessage::Pong { .. }) => Err(io_failure_str(
            "the node answered with a pong for a different ping",
        )),
        Some(MemberMessage::Announce { .. }) => Err(io_failure_str(
            "the node answered a ping with an announcement",
        )),
        Some(MemberMessage::Ack) => Err(io_failure_str("the node answered a ping with an ack")),
        // A member asking this node whether *it* is there, on the stream this node opened to ask
        // the same question. Nothing about that answers the ping that was sent.
        Some(MemberMessage::Ping { .. }) => Err(io_failure_str(
            "the node answered a ping with a ping of its own",
        )),
        // The member finished its side of the stream without answering.
        None => Err(no_answer(connection, node, limit)),
    }
}

/// What to say about a connection to a member that produced no answer.
///
/// The member protocol has one refusal, and it has to be reportable apart from the rest: that
/// member was reached and said it does not list this node. Everything else a connection can do
/// without producing an answer — hang up, fall over, sit there until this node's limit runs out —
/// is the same thing to the person who asked: a member that did not answer.
fn no_answer(connection: &Connection, node: [u8; 32], limit: Duration) -> Failure {
    match refused(connection) {
        Some(reason) => Failure::Rejected { node, reason },
        None => Failure::Timeout { after: limit },
    }
}

/// Why this node's own member-protocol refusal reached the dialler, if that is why this
/// connection stopped answering.
///
/// Membership is settled from the handshake, before a message is read, so a member that does not
/// list this node never sends a message about it: it closes the connection with
/// [`CLOSE_NOT_MEMBER`] and a reason the dialler can read, and this is where that reason arrives.
fn refused(connection: &Connection) -> Option<String> {
    match connection.close_reason() {
        Some(ConnectionError::ApplicationClosed(close)) if close.error_code == CLOSE_NOT_MEMBER => {
            Some(String::from_utf8_lossy(close.reason.as_ref()).into_owned())
        }
        _ => None,
    }
}

/// A nonce for a ping: random, so that a pong can only ever be an answer to the ping being sent
/// now.
fn random_nonce() -> [u8; PING_NONCE_LEN] {
    let mut nonce = [0u8; PING_NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce);

    nonce
}

/// A failure with no variant of its own, in the shape the local socket carries.
fn io_failure_from(err: Error) -> Failure {
    io_failure_str(&err.to_string())
}

/// A [`Failure`] carrying `message` as the node would have reported it.
///
/// [`Failure`]: crate::protocol::Failure
fn io_failure_str(message: &str) -> Failure {
    Failure::Io {
        message: message.to_string(),
    }
}
