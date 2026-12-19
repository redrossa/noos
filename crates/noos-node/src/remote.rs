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
//! - `noos/join/2`, which anyone may open. A joiner is not a member yet, so membership
//!   cannot be what lets it in, and it is safe to open that to strangers because nothing
//!   in a join depends on the caller being trusted already: what a joiner has to present
//!   is the one-time secret the invite carried. `JoinHandler` believes one thing beyond
//!   the secret, and that is the identity the handshake gave it — see
//!   [who the offer is from](#who-the-offer-is-from) below.
//! - `noos/member/2`, for members only. [`MemberHandler`] reads one message from anyone,
//!   the hello, and settles membership before it reads another, closing the connection
//!   with a reason a stranger can act on when the dialler is not a member. See [the hello
//!   and the sync](#the-hello-and-the-sync).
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
//! # Stamps on the wire
//!
//! Joins and leaves carry stamps (see [`membership`](crate::membership)), and every message
//! that carries a change carries its stamp, so a receiver merges the change rather than
//! making it its own:
//!
//! - The offer carries the joiner's counter, and the inviter stamps the join above both
//!   its own counter and the joiner's. A joiner's counter is at least the stamp of any leave
//!   it made, so its new join beats that leave everywhere, even where the inviter never
//!   heard of it. Example: J left at 10 and M heard, the inviter's counter is 3. Stamped
//!   from the inviter's counter alone the join would be 4, and M would keep J out; stamped
//!   above both it is 11, and M lets J in.
//! - The answer carries the inviter's counter and whole record, removal markers included,
//!   plus an entry for the inviter itself. The joiner merges it, and its counter moves past
//!   all of it.
//! - An announcement carries the joiner's entry as the inviter stamped it. A member that
//!   hears it late, after a newer leave for the same node, keeps the leave.
//!
//! A member that was not reached does not fail the join. Membership is stored rather than
//! observed, so that member is still a member and the joiner was still told about it, and
//! catching up is what the sync is for. What a member must not do is hold the join up, which
//! is what [`Config::announce_timeout`] is for.
//!
//! # The hello and the sync
//!
//! The problem: B was offline when C joined, so B holds `{A}` and A holds `{B, C}`. Nothing
//! tells B about C unless the two meet and compare. And the opposite: C left while A was not
//! listening, so A still lists C, and only C can say it left.
//!
//! So every new member connection, dialled or accepted, starts with a hello on its first
//! stream, before anything else travels on it:
//!
//! ```text
//! dialler                                answerer
//! Hello { network, counter }       ->
//!                                  <-    Welcome { network, counter }       same network, a member
//! Sync { counter, entries }        ->    merges, then
//!                                  <-    Sync { counter, entries }          its merged state
//! merges; the connection is ready for a ping or an announcement
//! ```
//!
//! The other answers to a hello:
//!
//! - Not in that network (left, or in another one): `NotInNetwork { counter }`, which says
//!   nothing about which network the answerer is in, if any. The dialler records the
//!   answerer's leave at that stamp, recorded by the answerer: iroh authenticated the
//!   connection, so it is the answerer itself saying so. The stamp is a fresh one above both
//!   counters, so it beats every join the dialler holds for it (see
//!   [`NetworkStore::greet`](crate::network_store::NetworkStore::greet)).
//! - The same network, from a node the answerer does not list: the connection is closed as
//!   not a member, and nothing the dialler sent is read.
//!
//! - Not in that network, part-way through a join of its own: the connection is closed as
//!   "joining", with no stamp. A "not in your network" then could be stamped above the join
//!   the inviter is stamping, and beat it (see
//!   [`NetworkStore::start_join`](crate::network_store::NetworkStore::start_join)).
//!
//! A held connection is reused as before, so a second ping on it does not sync again. Lists
//! for different network IDs are never merged.
//!
//! # Addresses
//!
//! A node holds no entry for itself, so nothing in its entries says where it is. Each side
//! of a sync therefore also sends the address it is on now, stamped with the sync's counter,
//! and the receiver merges it into the sender's entry like any address: the newer one wins.
//!
//! The problem: B joined at stamp 5 on port 1000, so its members hold that address at 5, and
//! B's counter is 5 too. B restarts on port 2000. Stamped 5, the new address would tie with
//! the old one, and a tie is settled by the addresses, so half the time the old one would
//! stay. So a node moves its counter on before it advertises an address it has not
//! advertised in this run (see
//! [`NetworkStore::advertise`](crate::network_store::NetworkStore::advertise)): port 2000
//! goes out at 6, and wins.
//!
//! Only the sender's own address is taken, and only into an entry the receiver has: iroh
//! authenticated the connection, so a member can move itself, never somebody else, and an
//! address never adds a node.
//!
//! # Syncing at start
//!
//! A node in a network dials every member as it starts, in parallel and in the background,
//! each within [`Config::announce_timeout`](crate::Config::announce_timeout), so the hello and
//! the sync run with nobody asking. That is what brings a node that was offline the joins and
//! leaves it missed, and tells its members the address it came back on. Starting does not
//! wait for it, and a member that is not there is one it syncs with later. A node in no
//! network dials no one.
//!
//! # Leaving
//!
//! A node that leaves stamps its leave with the next value of its counter, and sends it to
//! every member it can reach as [`MemberMessage::Leaving`], while it is still in the network:
//! a member connection starts with a hello for it. The receiver records the sender's leave
//! at that stamp, recorded by the sender, and acknowledges it. Only the sender's own leave is
//! taken: iroh authenticated the connection, so a `Leaving` recorded by anyone else, or one
//! that is a join, is not stored and not acknowledged.
//!
//! The leaver then forgets the network and hangs up on every member, so a member that held a
//! connection to it dials again, says hello, and is answered "not in your network".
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
    Endpoint, EndpointAddr, EndpointId,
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
    Error, Invite, NetworkId, NodeId, Pong, Result,
    connections::Connections,
    frame,
    invite::InviteSlot,
    key_exchange,
    membership::{Addr, Change, Entry, Stamp, Status},
    network_store::{Greeting, NetworkStore},
    protocol::Failure,
};

/// The ALPN a joiner dials the node it was invited to.
///
/// Its version is in the name: a join protocol that changes shape is `noos/join/3`, and a
/// node that does not speak it simply does not answer that dial. Version 2 is the first
/// whose messages carry stamps: the offer carries the joiner's counter, and the answer the
/// inviter's whole stamped record.
pub(crate) const JOIN_ALPN: &[u8] = b"noos/join/2";

/// The ALPN members dial each other on.
///
/// Version 2: an announcement carries the stamped entry, not a bare address.
pub(crate) const MEMBER_ALPN: &[u8] = b"noos/member/2";

/// How many bytes a ping nonce is.
///
/// Part of the wire format, like the order of the message variants: a node and a member have
/// to agree on how long the thing a pong carries back is.
pub(crate) const PING_NONCE_LEN: usize = 16;

/// Why a node closed a `noos/member/2` connection: the dialler is not a member of its
/// network.
///
/// Application codes, not QUIC transport codes: they mean something about noos, and a
/// dialler that was refused can tell this apart from a connection that fell over.
const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// Why a node closed a `noos/join/2` connection that never made an offer: there was no
/// join in it to answer.
const CLOSE_NO_OFFER: VarInt = VarInt::from_u32(2);

/// Why a node closed a `noos/member/2` connection that did not start with a hello and a
/// sync: nothing travels on a member connection before the two sides have synced.
const CLOSE_NO_HELLO: VarInt = VarInt::from_u32(4);

/// Why a node hung up on a connection it dialled, once there was nothing more to say on it:
/// the hello failed, or was answered "not in your network".
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// Why a node closed a member connection whose hello it will not answer yet: it is part-way
/// through a join. See [`NetworkStore::start_join`].
const CLOSE_JOINING: VarInt = VarInt::from_u32(5);

/// The reason sent with [`CLOSE_JOINING`].
const JOINING_REASON: &[u8] = b"this node is joining a network: try again once it has";

/// The reason sent with [`CLOSE_NOT_MEMBER`].
const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// The reason sent with [`CLOSE_NO_HELLO`].
const NO_HELLO_REASON: &[u8] = b"a member connection starts with a hello and a sync";

/// What a ping reports for a member that answered "not in your network".
const NOT_IN_NETWORK_REASON: &str = "not in this node's network any more";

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

/// What a join is refused for when the joiner was removed from this node's network.
///
/// The words are what a joiner tells apart from every other refusal, because the join protocol
/// has one refusal and an older joiner has to be able to read it: the joiner reports this one
/// as removed, and an older joiner as any other refusal.
const REMOVED_REASON: &str = "this node was removed from that network";

/// A message on `noos/member/2`.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum MemberMessage {
    /// "This node is a member of our network now, as of this stamp."
    ///
    /// What a member sends to the other members after a join, so a member that was
    /// offline learns about the new one. The address travels with the ID because there is
    /// often no lookup service to ask for it afterwards. The stamp travels so the receiver
    /// merges the join rather than making it its own: a join announced late loses to a
    /// newer leave the receiver already holds.
    Announce {
        /// The announced member's entry, as the node that admitted it recorded it.
        entry: WireEntry,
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
    /// "I am in this network, and this is my counter."
    ///
    /// What the dialler sends first on every new connection, before anything else travels
    /// on it. See [the hello](self#the-hello-and-the-sync).
    Hello {
        /// The network the dialler claims, as its exact bytes.
        network: [u8; NetworkId::LEN],
        /// The dialler's counter.
        counter: Stamp,
    },
    /// "So am I": the answer to a hello from a member of the answerer's own network. The
    /// dialler's [`Sync`](MemberMessage::Sync) follows.
    Welcome {
        /// The answerer's network, the one the hello claimed.
        network: [u8; NetworkId::LEN],
        /// The answerer's counter.
        counter: Stamp,
    },
    /// "I am not in your network": the answer to a hello for a network the answerer is not
    /// in, whether it left or is in another one. Which one, if any, is not said.
    ///
    /// The dialler records the answerer's leave at this stamp, recorded by the answerer.
    NotInNetwork {
        /// A fresh stamp from the answerer's counter, above the dialler's.
        counter: Stamp,
    },
    /// One side's whole state: what each side of a new connection sends the other, the
    /// dialler first, and merges.
    Sync {
        /// The sender's counter.
        counter: Stamp,
        /// Every entry the sender holds, removal markers included.
        entries: Vec<WireEntry>,
        /// The address the sender is on now, stamped with `counter`. A node holds no entry
        /// for itself, so this is how its members learn it moved. See
        /// [addresses](self#addresses).
        addr: EndpointAddr,
    },
    /// "I am leaving": the sender's own leave, stamped from its counter and recorded by
    /// itself. Answered with [`Ack`](MemberMessage::Ack) once stored.
    ///
    /// Only the sender's own: a change recorded by any other node, or one that is not a
    /// leave, is not stored and not acknowledged. See [leaving](self#leaving).
    Leaving {
        /// The leave.
        change: WireChange,
    },
}

/// A message on `noos/join/2`.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum JoinMessage {
    /// What the joiner sends first: the secret its invite carried, its own address, and
    /// its counter.
    ///
    /// The address travels because it is what the other members will dial this node on:
    /// there is often no service to look an address up afterwards. The counter travels so
    /// the inviter stamps the join above it, and so above any leave this joiner made
    /// earlier, whether the inviter heard of that leave or not.
    Offer {
        /// The secret from the invite, presented as it was issued.
        secret: [u8; Invite::SECRET_LEN],
        /// The joiner as it advertises itself, which has to be the node that is dialling.
        joiner: EndpointAddr,
        /// The joiner's counter.
        counter: Stamp,
    },
    /// The network the joiner is now in, and the inviter's whole state, which the joiner
    /// merges into its own.
    ///
    /// Every entry the inviter holds, removal markers included: a joiner that did not know
    /// a node had left could be handed that node again by an older member list. Plus one
    /// for the inviter itself, which is the one member this joiner can certainly dial
    /// today, and which is not in the inviter's own record, since that holds only the other
    /// nodes. The joiner's own entry is there too, and the joiner drops it.
    Accepted {
        /// The network, as its exact bytes.
        network: [u8; NetworkId::LEN],
        /// The inviter's counter, once the join was stamped.
        counter: Stamp,
        /// The inviter's entries, and its own.
        entries: Vec<WireEntry>,
    },
    /// No network, and why.
    Rejected {
        /// What was refused, which never says which thing was wrong with a code.
        reason: String,
    },
}

/// One [`Entry`] as it travels.
///
/// The node is the address's ID rather than a field of its own, so an entry cannot name one
/// node and carry another's address.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WireEntry {
    /// The node, and where it was last known to be dialable.
    addr: EndpointAddr,
    /// When that address was learned.
    addr_stamp: Stamp,
    /// Its latest join or leave.
    change: WireChange,
}

/// A [`Change`] as it travels.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WireChange {
    stamp: Stamp,
    /// The node that recorded the change.
    by: EndpointId,
    status: WireStatus,
}

/// A [`Status`] as it travels. The order of the variants is part of the encoding.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum WireStatus {
    Joined,
    Left,
}

impl From<&Entry> for WireEntry {
    fn from(entry: &Entry) -> Self {
        WireEntry {
            addr: entry.addr.addr.clone(),
            addr_stamp: entry.addr.stamp,
            change: WireChange::from(&entry.change),
        }
    }
}

impl From<&Change> for WireChange {
    fn from(change: &Change) -> Self {
        WireChange {
            stamp: change.stamp,
            by: change.by.into(),
            status: match change.status {
                Status::Joined => WireStatus::Joined,
                Status::Left => WireStatus::Left,
            },
        }
    }
}

impl From<WireChange> for Change {
    fn from(wire: WireChange) -> Self {
        Change {
            stamp: wire.stamp,
            by: NodeId::from(wire.by),
            status: match wire.status {
                WireStatus::Joined => Status::Joined,
                WireStatus::Left => Status::Left,
            },
        }
    }
}

impl From<WireEntry> for Entry {
    fn from(wire: WireEntry) -> Self {
        Entry {
            node: NodeId::from(wire.addr.id),
            addr: Addr {
                stamp: wire.addr_stamp,
                addr: wire.addr,
            },
            change: Change::from(wire.change),
        }
    }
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

/// `noos/join/2`: open to anyone, because a joiner is not a member yet.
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
        joiner_counter: Stamp,
    ) -> JoinMessage {
        if NodeId::from(joiner.id) != dialler {
            return JoinMessage::Rejected {
                reason: NOT_THE_DIALLER_REASON.to_string(),
            };
        }

        // Removed for good, whatever code it holds, and the code is left for a node that may
        // use it: refusing a removed node changes nothing here.
        if self.store.is_removed(dialler) {
            return JoinMessage::Rejected {
                reason: REMOVED_REASON.to_string(),
            };
        }

        if !self.invites.redeem(&secret) {
            return JoinMessage::Rejected {
                reason: BAD_CODE_REASON.to_string(),
            };
        }

        let admitted = match self.store.accept_join(joiner, joiner_counter) {
            Ok(accepted) => accepted,
            // Removed between the check above and the record.
            Err(Error::Removed { .. }) => {
                return JoinMessage::Rejected {
                    reason: REMOVED_REASON.to_string(),
                };
            }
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
        self.announce(&admitted.joined, &admitted.others).await;

        // This node as of the join: a member, on the address it has now. Stamped with the
        // join's stamp, which is above everything this node had heard, so it wins over any
        // older entry another member holds for this node, and its address is the newest.
        let this_node = Entry::joined(
            self.endpoint.addr(),
            admitted.joined.change.stamp,
            admitted.joined.change.by,
        );

        let entries = admitted
            .entries
            .iter()
            .chain(std::iter::once(&this_node))
            .map(WireEntry::from)
            .collect();

        JoinMessage::Accepted {
            network: *admitted.network.as_bytes(),
            counter: admitted.counter,
            entries,
        }
    }

    /// Tell every node in `members` about `joiner`'s join, finishing only once each of them
    /// has answered or run out of time.
    ///
    /// In parallel: a member is waited for `announce_timeout` and those waits overlap, so ten
    /// unreachable members cost one timeout rather than ten, and a join does not get slower
    /// as a network gets bigger.
    async fn announce(&self, joiner: &Entry, members: &[EndpointAddr]) {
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
            // Which members took an announcement is not reported to anyone yet: nothing acts on
            // it, because a member told nothing is caught by the member lists being exchanged,
            // which has to work regardless. A *panic* is not an announcement that failed, and
            // swallowing one here would turn a node that broke into a join that reported
            // success.
            if let Err(err) = done
                && err.is_panic()
            {
                std::panic::resume_unwind(err.into_panic());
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
        // a connection on `noos/join/2` that opens no stream at all, and a stream that never
        // carries an offer.
        let budget = JoinBudget::start(self.join_limit);

        // The peer hung up or broke the stream, or this node ran out of the time it allows a
        // join before a stream appeared: all three are a connection with no join in it.
        let Ok(Ok((mut send, mut recv))) =
            timeout_at(budget.deadline(), connection.accept_bi()).await
        else {
            connection.close(CLOSE_NO_OFFER, NO_OFFER_REASON);
            return Ok(());
        };

        let offer = match timeout_at(budget.deadline(), frame::recv(&mut recv)).await {
            Err(_expired) => None,
            Ok(Ok(Some(JoinMessage::Offer {
                secret,
                joiner,
                counter,
            }))) => Some((secret, joiner, counter)),
            // A connection that hung up, or said something other than an offer, has no
            // join in it. A frame this protocol cannot read is the same answer.
            Ok(_) => None,
        };

        let Some((secret, joiner, counter)) = offer else {
            connection.close(CLOSE_NO_OFFER, NO_OFFER_REASON);
            return Ok(());
        };

        let answer = self.admit(dialler, secret, joiner, counter).await;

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
/// for it, and this node's counter goes with it. On acceptance the network and the
/// inviter's record, merged into this node's, are on disk before this returns, so a node that reports a network has the file that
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

    // From here until this returns, a hello is answered with no stamp: see
    // [`NetworkStore::start_join`]. The offer carries the counter read with it.
    let join = store.start_join();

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
        offer_on(connection, joiner, secret, join.counter, store, inviter_id),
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
    counter: Stamp,
    store: &NetworkStore,
    inviter_id: [u8; 32],
) -> Result<(), Failure> {
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .map_err(|err| io_failure_str(&format!("opening a join stream: {err}")))?;

    let offer = JoinMessage::Offer {
        secret,
        joiner,
        counter,
    };
    frame::send(&mut send, &offer)
        .await
        .map_err(|err| io_failure_from(&err))?;
    send.finish()
        .map_err(|err| io_failure_str(&format!("finishing the join stream: {err}")))?;

    match frame::recv(&mut recv)
        .await
        .map_err(|err| io_failure_from(&err))?
    {
        Some(JoinMessage::Accepted {
            network,
            counter,
            entries,
        }) => {
            let entries: Vec<Entry> = entries.into_iter().map(Entry::from).collect();
            match store.record_join(NetworkId::from_bytes(network), counter, &entries) {
                Ok(()) => Ok(()),
                // Two joins landing at once can disagree about which network this node is
                // in. The record already holding one is reported as the refusal it is,
                // rather than as a failure to write.
                Err(Error::AlreadyInNetwork { network }) => Err(Failure::AlreadyInNetwork {
                    network: *network.as_bytes(),
                }),
                Err(err) => Err(io_failure_from(&err)),
            }
        }
        Some(JoinMessage::Rejected { reason }) if reason == REMOVED_REASON => {
            Err(Failure::Removed { node: inviter_id })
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

/// What this node dials a member with: its endpoint, the members it has dialled (see
/// [`key_exchange::connect`]), and the member protocol, which says whether the member still
/// counts this node as one of its own.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Dialler<'a> {
    pub(crate) endpoint: &'a Endpoint,
    pub(crate) dialled: &'a key_exchange::Dialled,
    pub(crate) members: &'a MemberHandler,
}

/// `noos/member/2`: members of this node's network only.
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
    /// This node, for the address it sends in a sync and for the dials it makes as it
    /// starts.
    endpoint: Endpoint,
    /// The connections this node holds to its members: a member dialled once is dialled once, and
    /// what a member's link reports is what this record holds.
    connections: Connections,
}

impl MemberHandler {
    pub(crate) fn new(
        store: Arc<NetworkStore>,
        connections: Connections,
        endpoint: Endpoint,
    ) -> Self {
        Self {
            store,
            endpoint,
            connections,
        }
    }

    /// Dial every member, in parallel, each within `within`, so each says hello and syncs:
    /// what a node does as it starts, with nobody asking. See
    /// [syncing at start](self#syncing-at-start).
    ///
    /// Best effort, like an announcement: a member that is not there is one this node syncs
    /// with later, when either of them dials the other. A member already connected, because
    /// it dialled this node first, is not dialled again: that connection synced already.
    pub(crate) async fn sync_with_members(&self, within: Duration) {
        let mut waiting = JoinSet::new();

        for target in self.store.members_to_sync() {
            let me = self.clone();
            waiting.spawn(async move {
                let _ = me.connection(&me.endpoint, &target, within).await;
            });
        }

        while let Some(done) = waiting.join_next().await {
            if let Err(err) = done
                && err.is_panic()
            {
                std::panic::resume_unwind(err.into_panic());
            }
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

        Ok(Pong {
            rtt,
            route,
            post_quantum: key_exchange::is_post_quantum(&connection),
        })
    }

    /// Tell one member about a new one's `joiner` entry, finishing once it has acknowledged or
    /// run out of time.
    ///
    /// The limit covers the connection as well as the answer: a member that is gone makes the dial
    /// itself wait, and that is the wait a join must not inherit. An announcement nobody answered
    /// takes that connection out of the record too, so a member this node could not talk to is not
    /// left looking connected.
    pub(crate) async fn announce(
        &self,
        endpoint: &Endpoint,
        member: &EndpointAddr,
        joiner: &Entry,
        within: Duration,
    ) -> Result<(), AnnounceError> {
        let announcement = MemberMessage::Announce {
            entry: WireEntry::from(joiner),
        };

        self.deliver(endpoint, member, &announcement, within).await
    }

    /// Tell one member this node is leaving, with `left`, its own stamped leave, finishing
    /// once it has acknowledged or run out of time: the same limits as an announcement.
    pub(crate) async fn leaving(
        &self,
        endpoint: &Endpoint,
        member: &EndpointAddr,
        left: &Change,
        within: Duration,
    ) -> Result<(), AnnounceError> {
        let leaving = MemberMessage::Leaving {
            change: WireChange::from(left),
        };

        self.deliver(endpoint, member, &leaving, within).await
    }

    /// Tell every member in `members` that this node is leaving, in parallel, each within
    /// `within`: the first half of [leaving](self#leaving). Best effort: which members heard
    /// it is not reported, because the ones that did not learn it later either way.
    pub(crate) async fn leave(
        &self,
        endpoint: &Endpoint,
        members: &[EndpointAddr],
        left: &Change,
        within: Duration,
    ) {
        let mut waiting = JoinSet::new();

        for target in members {
            let me = self.clone();
            let endpoint = endpoint.clone();
            let target = target.clone();
            let left = *left;

            waiting.spawn(async move { me.leaving(&endpoint, &target, &left, within).await });
        }

        while let Some(done) = waiting.join_next().await {
            if let Err(err) = done
                && err.is_panic()
            {
                std::panic::resume_unwind(err.into_panic());
            }
        }
    }

    /// Send `message` to one member and wait for its acknowledgement, all within `within`.
    async fn deliver(
        &self,
        endpoint: &Endpoint,
        member: &EndpointAddr,
        message: &MemberMessage,
        within: Duration,
    ) -> Result<(), AnnounceError> {
        let node = NodeId::from(member.id);

        let timed =
            tokio::time::timeout(within, self.tell(endpoint, member, message, within)).await;
        let outcome = match timed {
            Err(_expired) => Err(AnnounceError::Unreachable),
            Ok(outcome) => outcome,
        };

        if outcome.is_err() {
            self.connections.forget(node);
        }

        outcome
    }

    /// Reach `member`, send it `message`, and wait until it says it stored it.
    ///
    /// Waiting for the acknowledgement is what makes an announcement observable rather than
    /// fire-and-forget: a member that answered has the new member in its record already.
    async fn tell(
        &self,
        endpoint: &Endpoint,
        member: &EndpointAddr,
        message: &MemberMessage,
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

        frame::send(&mut send, message)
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
            Some(_) | None => Err(AnnounceError::NotStored),
        }
    }

    /// A live connection to `member`: the one this node already holds for it, or a fresh dial
    /// that has said hello and synced.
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
    ///
    /// A fresh connection is used for nothing until the hello and the sync are done (see
    /// [`MemberHandler::hello`]), and `limit` covers those too: a member that took the dial and
    /// never answered the hello is a timeout, like one that never answers a ping.
    pub(crate) async fn connection(
        &self,
        endpoint: &Endpoint,
        member: &EndpointAddr,
        limit: Duration,
    ) -> Result<Connection, Failure> {
        let node = NodeId::from(member.id);
        let deadline = Instant::now() + limit;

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

        let greeted = timeout_at(deadline, self.hello(&connection, member, limit)).await;
        let greeted = match greeted {
            Err(_expired) => Err(Failure::Timeout { after: limit }),
            Ok(outcome) => outcome,
        };
        if let Err(failure) = greeted {
            // Read first, then hung up on: what made the hello fail may be the reason the
            // member closed the connection with.
            connection.close(CLOSE_DONE, b"done");
            return Err(failure);
        }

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

    /// Say hello on a connection this node just dialled to `member`, and sync if welcomed.
    ///
    /// The dialler's half of [the hello and the sync](self#the-hello-and-the-sync): hello with
    /// this node's network and counter; on a welcome, send this node's state and merge the
    /// member's. On "not in your network", record the member's leave at the stamp it answered
    /// with, recorded by the member, and report it as a refusal.
    async fn hello(
        &self,
        connection: &Connection,
        member: &EndpointAddr,
        limit: Duration,
    ) -> Result<(), Failure> {
        let node = NodeId::from(member.id);
        let node_id = *member.id.as_bytes();
        let lost = || no_answer(connection, node_id, limit);

        let no_network =
            || io_failure_str("this node is in no network, so it has no member to reach");
        if self.store.network_id().is_none() {
            return Err(no_network());
        }
        let own = self.endpoint.addr();
        self.store
            .advertise(&own)
            .map_err(|err| io_failure_from(&err))?;
        let Some((network, counter, entries)) = self.store.sync_state() else {
            return Err(no_network());
        };

        let (mut send, mut recv) = connection.open_bi().await.map_err(|_| lost())?;
        let hello = MemberMessage::Hello {
            network: *network.as_bytes(),
            counter,
        };
        frame::send(&mut send, &hello).await.map_err(|_| lost())?;

        match frame::recv(&mut recv).await.map_err(|_| lost())? {
            Some(MemberMessage::Welcome {
                network: theirs, ..
            }) if theirs == *network.as_bytes() => (),
            Some(MemberMessage::Welcome { .. }) => {
                return Err(io_failure_str(
                    "the member answered a hello for another network",
                ));
            }
            Some(MemberMessage::NotInNetwork { counter }) => {
                // The connection is iroh-authenticated as that member, so this is the member
                // itself saying it left, which only it can.
                self.store
                    .record_left(node, counter)
                    .map_err(|err| io_failure_from(&err))?;
                return Err(Failure::Rejected {
                    node: node_id,
                    reason: NOT_IN_NETWORK_REASON.to_string(),
                });
            }
            Some(_) => {
                return Err(io_failure_str(
                    "the member answered a hello with something else",
                ));
            }
            None => return Err(lost()),
        }

        let sync = MemberMessage::Sync {
            counter,
            entries: entries.iter().map(WireEntry::from).collect(),
            addr: own,
        };
        frame::send(&mut send, &sync).await.map_err(|_| lost())?;
        send.finish().map_err(|_| lost())?;

        let Some(MemberMessage::Sync {
            counter,
            entries,
            addr,
        }) = frame::recv(&mut recv).await.map_err(|_| lost())?
        else {
            return Err(io_failure_str(
                "the member answered a sync with something else",
            ));
        };
        let entries: Vec<Entry> = entries.into_iter().map(Entry::from).collect();

        match self
            .store
            .sync(network, node, counter, &entries, &addr)
            .map_err(|err| io_failure_from(&err))?
        {
            Some(_) => Ok(()),
            None => Err(io_failure_str("this node left the network during the sync")),
        }
    }

    /// Answer the hello a member connection starts with, and sync if the dialler is a member
    /// of this node's network. Whether it synced is whether the connection may be used.
    ///
    /// The answerer's half of [the hello and the sync](self#the-hello-and-the-sync).
    async fn answer_hello(&self, connection: &Connection) -> Result<bool, AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        let Ok((mut send, mut recv)) = connection.accept_bi().await else {
            return Ok(false);
        };

        let Some(MemberMessage::Hello { network, counter }) = frame::recv(&mut recv)
            .await
            .map_err(AcceptError::from_err)?
        else {
            connection.close(CLOSE_NO_HELLO, NO_HELLO_REASON);
            return Ok(false);
        };
        let claimed = NetworkId::from_bytes(network);

        let greeting = self
            .store
            .greet(claimed, remote, counter)
            .map_err(AcceptError::from_err)?;
        let welcome = match greeting {
            Greeting::NotMember => {
                connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
                return Ok(false);
            }
            Greeting::Joining => {
                connection.close(CLOSE_JOINING, JOINING_REASON);
                return Ok(false);
            }
            Greeting::NotInNetwork { counter } => {
                frame::send(&mut send, &MemberMessage::NotInNetwork { counter })
                    .await
                    .map_err(AcceptError::from_err)?;
                send.finish()?;
                // Held until the dialler hangs up, which it does once it has the answer:
                // closing first is how an answer that was sent turns into one that never
                // arrived.
                let _ = connection.closed().await;
                return Ok(false);
            }
            Greeting::Welcome { network, counter } => MemberMessage::Welcome {
                network: *network.as_bytes(),
                counter,
            },
        };
        frame::send(&mut send, &welcome)
            .await
            .map_err(AcceptError::from_err)?;

        let Some(MemberMessage::Sync {
            counter,
            entries,
            addr,
        }) = frame::recv(&mut recv)
            .await
            .map_err(AcceptError::from_err)?
        else {
            connection.close(CLOSE_NO_HELLO, NO_HELLO_REASON);
            return Ok(false);
        };
        let entries: Vec<Entry> = entries.into_iter().map(Entry::from).collect();

        // Before the merge, so the counter this node answers with is the one its address
        // is stamped with.
        let own = self.endpoint.addr();
        self.store.advertise(&own).map_err(AcceptError::from_err)?;

        // Merged and written down before the answer, so a dialler that has this node's sync
        // knows this node has its state.
        let Some((counter, entries)) = self
            .store
            .sync(claimed, remote, counter, &entries, &addr)
            .map_err(AcceptError::from_err)?
        else {
            // This node left the network between the hello and the sync.
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(false);
        };

        let sync = MemberMessage::Sync {
            counter,
            entries: entries.iter().map(WireEntry::from).collect(),
            addr: own,
        };
        frame::send(&mut send, &sync)
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;

        Ok(true)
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

                // A member removed since the connection was made is a member no more: it is hung up
                // on with the reason a stranger gets, before anything it sent is acted on.
                if self.store.is_removed(remote) {
                    connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
                    return Ok(());
                }

                // Whatever arrives is a use of this connection, which is what moves its idle window
                // on: a member this node is still hearing from is a member this node keeps.
                self.connections.used(remote, &connection);

                match message {
                    MemberMessage::Announce { entry } => {
                        // Merged with the stamp it came with, and written to the record
                        // before this arm goes any further. An entry naming this node is
                        // dropped by the store: a record holds the *other* nodes.
                        self.store
                            .merge(&[Entry::from(entry)])
                            .map_err(AcceptError::from_err)?;

                        // Only now: an `Ack` means the record already names the node.
                        frame::send(&mut send, &MemberMessage::Ack)
                            .await
                            .map_err(AcceptError::from_err)?;
                    }
                    // A member's own leave, stored before it is acknowledged. Anything else in
                    // a `Leaving` — a change some other node recorded, or a join — is not this
                    // member's to say, and is answered with nothing.
                    MemberMessage::Leaving { change } => {
                        let change = Change::from(change);
                        if change.by != remote || change.status != Status::Left {
                            continue;
                        }

                        self.store
                            .record_left(remote, change.stamp)
                            .map_err(AcceptError::from_err)?;

                        frame::send(&mut send, &MemberMessage::Ack)
                            .await
                            .map_err(AcceptError::from_err)?;
                    }
                    // An answer to an announcement this node never sent, or to a ping it never
                    // asked: there is nothing to do with it, and nothing to believe. The same
                    // for a hello or a sync after the first stream: a connection syncs once, when
                    // it is new.
                    MemberMessage::Ack
                    | MemberMessage::Pong { .. }
                    | MemberMessage::Hello { .. }
                    | MemberMessage::Welcome { .. }
                    | MemberMessage::NotInNetwork { .. }
                    | MemberMessage::Sync { .. } => (),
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
        let remote = NodeId::from(connection.remote_id());

        // The hello, and the sync if it is a member, before anything else: a member's other
        // messages are only read once it is known to be one. Bounded by the idle window, so a
        // dialler that never says hello does not hold a handler open for longer than an unused
        // member connection would be.
        let greeted =
            tokio::time::timeout(self.connections.idle(), self.answer_hello(&connection)).await;
        match greeted {
            Ok(Ok(true)) => (),
            Ok(Ok(false)) | Err(_) => return Ok(()),
            Ok(Err(err)) => return Err(err),
        }

        // From here this node holds a connection to a member, which is what that member's link
        // reports, so it is recorded before a single byte of anything else is read.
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

    // A member refuses this node by closing the connection, which is something opening a
    // stream can fail on before anything was sent.
    let Ok((mut send, mut recv)) = connection.open_bi().await else {
        return Err(no_answer(connection, node, limit));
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
    let Ok(answer) = frame::recv(&mut recv).await else {
        return Err(no_answer(connection, node, limit));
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
        Some(
            MemberMessage::Hello { .. }
            | MemberMessage::Welcome { .. }
            | MemberMessage::NotInNetwork { .. }
            | MemberMessage::Sync { .. },
        ) => Err(io_failure_str(
            "the node answered a ping with part of a hello",
        )),
        Some(MemberMessage::Leaving { .. }) => {
            Err(io_failure_str("the node answered a ping with a leave"))
        }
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
        Some(ConnectionError::ApplicationClosed(close))
            if close.error_code == CLOSE_NOT_MEMBER || close.error_code == CLOSE_JOINING =>
        {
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
fn io_failure_from(err: &Error) -> Failure {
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
