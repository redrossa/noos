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
    network_name::JoinedName,
    network_store::{Greeting, NetworkStore},
    protocol::Failure,
};

fn sync_message(counter: Stamp, entries: &[Entry], own: EndpointAddr) -> MemberMessage {
    MemberMessage::Sync {
        counter,
        entries: entries.iter().map(WireEntry::from).collect(),
        addr: own,
    }
}

async fn wait_for_all<T: 'static>(mut waiting: JoinSet<T>) {
    while let Some(done) = waiting.join_next().await {
        if let Err(err) = done
            && err.is_panic()
        {
            std::panic::resume_unwind(err.into_panic());
        }
    }
}

pub(crate) const JOIN_ALPN: &[u8] = b"noos/join/2";

pub(crate) const MEMBER_ALPN: &[u8] = b"noos/member/2";

pub(crate) const PING_NONCE_LEN: usize = 16;

const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

const CLOSE_NO_OFFER: VarInt = VarInt::from_u32(2);

const CLOSE_NO_HELLO: VarInt = VarInt::from_u32(4);

const CLOSE_DONE: VarInt = VarInt::from_u32(0);

const CLOSE_JOINING: VarInt = VarInt::from_u32(5);

const JOINING_REASON: &[u8] = b"this node is joining a network: try again once it has";

const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

const NO_HELLO_REASON: &[u8] = b"a member connection starts with a hello and a sync";

const NOT_IN_NETWORK_REASON: &str = "not in this node's network any more";

const NO_OFFER_REASON: &[u8] = b"a join starts with an offer";

const BAD_CODE_REASON: &str = "invalid or expired code";

const NOT_THE_DIALLER_REASON: &str = "the offer does not name the node that is dialling";

const REMOVED_REASON: &str = "this node was removed from that network";

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum MemberMessage {
    Announce {
        entry: WireEntry,
    },
    Ack,
    Ping {
        nonce: [u8; PING_NONCE_LEN],
    },
    Pong {
        nonce: [u8; PING_NONCE_LEN],
    },
    Hello {
        network: [u8; NetworkId::LEN],
        counter: Stamp,
    },
    Welcome {
        network: [u8; NetworkId::LEN],
        counter: Stamp,
    },
    NotInNetwork {
        counter: Stamp,
    },
    Sync {
        counter: Stamp,
        entries: Vec<WireEntry>,
        addr: EndpointAddr,
    },
    Leaving {
        change: WireChange,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum JoinMessage {
    Offer {
        secret: [u8; Invite::SECRET_LEN],
        joiner: EndpointAddr,
        counter: Stamp,
    },
    Accepted {
        network: [u8; NetworkId::LEN],
        counter: Stamp,
        entries: Vec<WireEntry>,
    },
    Rejected {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WireEntry {
    addr: EndpointAddr,
    addr_stamp: Stamp,
    change: WireChange,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WireChange {
    stamp: Stamp,
    by: EndpointId,
    status: WireStatus,
}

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

#[derive(Debug, Clone, Copy)]
pub(crate) struct JoinBudget {
    limit: Duration,
    started: Instant,
}

impl JoinBudget {
    pub(crate) fn start(limit: Duration) -> Self {
        Self {
            limit,
            started: Instant::now(),
        }
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.started + self.limit
    }

    pub(crate) fn limit(&self) -> Duration {
        self.limit
    }

    pub(crate) fn exhausted(&self) -> String {
        format!(
            "no connection to the node the invite names within {:?}",
            self.limit
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct JoinHandler {
    store: Arc<NetworkStore>,
    invites: Arc<InviteSlot>,
    endpoint: Endpoint,
    announce_timeout: Duration,
    join_limit: Duration,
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
            Err(Error::Removed { .. }) => {
                return JoinMessage::Rejected {
                    reason: REMOVED_REASON.to_string(),
                };
            }
            Err(err) => {
                return JoinMessage::Rejected {
                    reason: format!("this node could not record the join: {err}"),
                };
            }
        };

        self.announce(&admitted.joined, &admitted.others).await;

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

        wait_for_all(waiting).await;
    }
}

impl ProtocolHandler for JoinHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let dialler = NodeId::from(connection.remote_id());

        let budget = JoinBudget::start(self.join_limit);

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
            Ok(_) => None,
        };

        let Some((secret, joiner, counter)) = offer else {
            connection.close(CLOSE_NO_OFFER, NO_OFFER_REASON);
            return Ok(());
        };

        let answer = self.admit(dialler, secret, joiner, counter).await;
        let name = match answer {
            JoinMessage::Accepted { network, .. } => {
                JoinedName::held(&self.store, NetworkId::from_bytes(network))
            }
            _ => JoinedName::none(),
        };

        frame::send_with_tail(&mut send, &answer, &name)
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;

        let _ = connection.closed().await;

        Ok(())
    }
}

pub(crate) async fn offer_join(
    endpoint: &Endpoint,
    store: &NetworkStore,
    joiner: EndpointAddr,
    inviter: &EndpointAddr,
    secret: &[u8],
    budget: &JoinBudget,
    takes_name: bool,
) -> Result<(), Failure> {
    let inviter_id = *inviter.id.as_bytes();

    if let Some(network) = store.network_id() {
        return Err(Failure::AlreadyInNetwork {
            network: *network.as_bytes(),
        });
    }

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

    let join = store.start_join();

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

    let answered = timeout_at(
        budget.deadline(),
        offer_on(
            connection,
            joiner,
            secret,
            join.counter,
            store,
            inviter_id,
            takes_name,
        ),
    )
    .await;

    match answered {
        Err(_expired) => Err(Failure::Timeout {
            after: budget.limit(),
        }),
        Ok(outcome) => outcome,
    }
}

async fn offer_on(
    connection: Connection,
    joiner: EndpointAddr,
    secret: [u8; Invite::SECRET_LEN],
    counter: Stamp,
    store: &NetworkStore,
    inviter_id: [u8; 32],
    takes_name: bool,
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

    let Some((answer, name)) = frame::recv_with_tail::<_, JoinMessage, JoinedName>(&mut recv)
        .await
        .map_err(|err| io_failure_from(&err))?
    else {
        return Err(Failure::Unreachable {
            node: inviter_id,
            reason: "the node closed the connection without answering".to_string(),
        });
    };
    let name = name.filter(|_| takes_name).and_then(JoinedName::read);
    match answer {
        JoinMessage::Accepted {
            network,
            counter,
            entries,
        } => {
            let entries: Vec<Entry> = entries.into_iter().map(Entry::from).collect();
            match store.record_join(NetworkId::from_bytes(network), counter, &entries, name) {
                Ok(()) => Ok(()),
                Err(Error::AlreadyInNetwork { network }) => Err(Failure::AlreadyInNetwork {
                    network: *network.as_bytes(),
                }),
                Err(err) => Err(io_failure_from(&err)),
            }
        }
        JoinMessage::Rejected { reason } if reason == REMOVED_REASON => {
            Err(Failure::Removed { node: inviter_id })
        }
        JoinMessage::Rejected { reason } => Err(Failure::Rejected {
            node: inviter_id,
            reason,
        }),
        JoinMessage::Offer { .. } => Err(Failure::Unreachable {
            node: inviter_id,
            reason: "the node answered a join with another join".to_string(),
        }),
    }
}

pub(crate) enum AnnounceError {
    Unreachable,
    NotStored,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Dialler<'a> {
    pub(crate) endpoint: &'a Endpoint,
    pub(crate) dialled: &'a key_exchange::Dialled,
    pub(crate) members: &'a MemberHandler,
}

#[derive(Debug, Clone)]
pub(crate) struct MemberHandler {
    store: Arc<NetworkStore>,
    endpoint: Endpoint,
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

    pub(crate) async fn sync_with_members(&self, within: Duration) {
        let mut waiting = JoinSet::new();

        for target in self.store.members_to_sync() {
            let me = self.clone();
            waiting.spawn(async move {
                let _ = me.connection(&me.endpoint, &target, within).await;
            });
        }

        wait_for_all(waiting).await;
    }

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

        wait_for_all(waiting).await;
    }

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

    async fn tell(
        &self,
        endpoint: &Endpoint,
        member: &EndpointAddr,
        message: &MemberMessage,
        within: Duration,
    ) -> Result<(), AnnounceError> {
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
            Some(_) | None => Err(AnnounceError::NotStored),
        }
    }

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

        let dialled =
            tokio::time::timeout(limit, endpoint.connect(member.clone(), MEMBER_ALPN)).await;

        let connection = match dialled {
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
            connection.close(CLOSE_DONE, b"done");
            return Err(failure);
        }

        self.connections.hold(node, &connection);

        let me = self.clone();
        let inbound = connection.clone();
        tokio::spawn(async move {
            let _ = me.serve(inbound).await;
        });

        Ok(connection)
    }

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

        let sync = sync_message(counter, &entries, own);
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

        let own = self.endpoint.addr();
        self.store.advertise(&own).map_err(AcceptError::from_err)?;

        let Some((counter, entries)) = self
            .store
            .sync(claimed, remote, counter, &entries, &addr)
            .map_err(AcceptError::from_err)?
        else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(false);
        };

        let sync = sync_message(counter, &entries, own);
        frame::send(&mut send, &sync)
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;

        Ok(true)
    }

    async fn serve(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        loop {
            let Ok((mut send, mut recv)) = connection.accept_bi().await else {
                break;
            };

            loop {
                let Some(message) = frame::recv(&mut recv)
                    .await
                    .map_err(AcceptError::from_err)?
                else {
                    break;
                };

                if self.store.is_removed(remote) {
                    connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
                    return Ok(());
                }

                self.connections.used(remote, &connection);

                match message {
                    MemberMessage::Announce { entry } => {
                        self.store
                            .merge(&[Entry::from(entry)])
                            .map_err(AcceptError::from_err)?;

                        frame::send(&mut send, &MemberMessage::Ack)
                            .await
                            .map_err(AcceptError::from_err)?;
                    }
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
                    MemberMessage::Ack
                    | MemberMessage::Pong { .. }
                    | MemberMessage::Hello { .. }
                    | MemberMessage::Welcome { .. }
                    | MemberMessage::NotInNetwork { .. }
                    | MemberMessage::Sync { .. } => (),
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

        let greeted =
            tokio::time::timeout(self.connections.idle(), self.answer_hello(&connection)).await;
        match greeted {
            Ok(Ok(true)) => (),
            Ok(Ok(false)) | Err(_) => return Ok(()),
            Ok(Err(err)) => return Err(err),
        }

        self.connections.hold(remote, &connection);

        self.serve(connection).await
    }
}

async fn ping_on(
    connection: &Connection,
    node: [u8; 32],
    limit: Duration,
) -> Result<Duration, Failure> {
    let nonce = random_nonce();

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
        Some(MemberMessage::Pong { .. }) => Err(io_failure_str(
            "the node answered with a pong for a different ping",
        )),
        Some(MemberMessage::Announce { .. }) => Err(io_failure_str(
            "the node answered a ping with an announcement",
        )),
        Some(MemberMessage::Ack) => Err(io_failure_str("the node answered a ping with an ack")),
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
        None => Err(no_answer(connection, node, limit)),
    }
}

fn no_answer(connection: &Connection, node: [u8; 32], limit: Duration) -> Failure {
    match refused(connection) {
        Some(reason) => Failure::Rejected { node, reason },
        None => Failure::Timeout { after: limit },
    }
}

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

fn random_nonce() -> [u8; PING_NONCE_LEN] {
    let mut nonce = [0u8; PING_NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce);

    nonce
}

fn io_failure_from(err: &Error) -> Failure {
    io_failure_str(&err.to_string())
}

fn io_failure_str(message: &str) -> Failure {
    Failure::Io {
        message: message.to_string(),
    }
}
