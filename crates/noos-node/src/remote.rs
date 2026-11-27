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
//! [`Config::announce_timeout`]: crate::Config::announce_timeout
//! [`JOIN_REQUEST_TIMEOUT`]: crate::JOIN_REQUEST_TIMEOUT
//!
//! [`Connection::remote_id`]: iroh::endpoint::Connection::remote_id

use std::sync::Arc;
use std::time::Duration;

use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{Connection, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use tokio::{
    task::JoinSet,
    time::{Instant, timeout_at},
};

use crate::{
    Error, Invite, NetworkId, NodeId, Result, frame, invite::InviteSlot,
    network_store::NetworkStore, protocol::Failure,
};

/// The ALPN a joiner dials the node it was invited to.
///
/// Its version is in the name: a join protocol that changes shape is `noos/join/2`, and a
/// node that does not speak it simply does not answer that dial.
pub(crate) const JOIN_ALPN: &[u8] = b"noos/join/1";

/// The ALPN members dial each other on.
pub(crate) const MEMBER_ALPN: &[u8] = b"noos/member/1";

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
}

impl JoinHandler {
    pub(crate) fn new(
        store: Arc<NetworkStore>,
        invites: Arc<InviteSlot>,
        endpoint: Endpoint,
        announce_timeout: Duration,
        join_limit: Duration,
    ) -> Self {
        Self {
            store,
            invites,
            endpoint,
            announce_timeout,
            join_limit,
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

        for member in members {
            let endpoint = self.endpoint.clone();
            let member = member.clone();
            let joiner = joiner.clone();
            let within = self.announce_timeout;

            waiting.spawn(async move { tell(&endpoint, &member, &joiner, within).await });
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
enum AnnounceError {
    /// The member could not be dialled, or dropped the connection before answering.
    Unreachable,
    /// The member answered something other than an acknowledgement, so it did not store the
    /// announcement.
    NotStored,
}

/// Tell one member about a new one, waiting at most `within` for the whole exchange.
///
/// The limit covers the dial as well as the answer: a member that is gone makes the dial
/// itself wait, and that is the wait a join must not inherit.
async fn tell(
    endpoint: &Endpoint,
    member: &EndpointAddr,
    joiner: &EndpointAddr,
    within: Duration,
) -> Result<(), AnnounceError> {
    tokio::time::timeout(within, announce_to(endpoint, member, joiner))
        .await
        .map_err(|_| AnnounceError::Unreachable)?
}

/// Dial `member` on the member protocol, announce `joiner` to it, and wait until it says it
/// stored that announcement.
///
/// Waiting for the acknowledgement is what makes an announcement observable rather than
/// fire-and-forget: a member that answered has the new member in its record already.
async fn announce_to(
    endpoint: &Endpoint,
    member: &EndpointAddr,
    joiner: &EndpointAddr,
) -> Result<(), AnnounceError> {
    let connection = endpoint
        .connect(member.clone(), MEMBER_ALPN)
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
        Some(MemberMessage::Announce { .. }) | None => Err(AnnounceError::NotStored),
    }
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

/// `noos/member/1`: members of this node's network only.
#[derive(Debug, Clone)]
pub(crate) struct MemberHandler {
    /// What this node's network is, shared with the local socket server, so membership
    /// has one copy per node no matter which protocol changed it.
    store: Arc<NetworkStore>,
    /// What this node is, so that an announcement naming it does not make it a member of
    /// its own network.
    this_node: NodeId,
}

impl MemberHandler {
    pub(crate) fn new(store: Arc<NetworkStore>, this_node: NodeId) -> Self {
        Self { store, this_node }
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

        let (mut send, mut recv) = connection.accept_bi().await?;

        // One announcement after another on the same stream: a member with several to tell
        // does not need a connection each.
        loop {
            match frame::recv(&mut recv)
                .await
                .map_err(AcceptError::from_err)?
            {
                Some(MemberMessage::Announce { member }) => {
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
                // An answer to an announcement this node never sent: there is nothing to
                // do with it, and nothing to believe.
                Some(MemberMessage::Ack) => (),
                // The member finished its side of the stream.
                None => break,
            }
        }

        send.finish()?;

        // Stay on the connection until the member closes it. Returning from `accept`
        // drops this node's last clone of it, and a connection closed while its own
        // answers are still buffered can lose them, which would turn an announcement that
        // arrived into one that looks like it did not.
        let _ = connection.closed().await;

        Ok(())
    }
}
