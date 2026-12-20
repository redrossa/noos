use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    future::Future,
    sync::Arc,
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{Connection, RecvStream, SendStream, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    sync::Notify,
    task::JoinSet,
    time::{Instant, timeout},
};

use crate::{
    NetworkId, NodeId, frame,
    key_exchange::{self, Dialled},
    membership::{Change, Stamp, Status},
    network_store::NetworkStore,
};

pub(crate) const TICK: Duration = Duration::from_secs(1);

pub(crate) const RETRY: Duration = Duration::from_secs(2);

pub(crate) const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

pub(crate) const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

pub(crate) const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

pub(crate) const CLOSE_DONE: VarInt = VarInt::from_u32(0);

pub(crate) fn refuse(connection: &Connection) {
    connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
}

pub(crate) trait Claim {
    fn claimed(&self) -> Option<[u8; NetworkId::LEN]>;
}

impl<M: Claim, T> Claim for (M, T) {
    fn claimed(&self) -> Option<[u8; NetworkId::LEN]> {
        self.0.claimed()
    }
}

pub(crate) async fn answer_within<T>(
    limit: Duration,
    connection: &Connection,
    answer: impl Future<Output = Result<T, AcceptError>>,
) -> Result<(), AcceptError> {
    let answered = timeout(limit, answer).await;
    if let Ok(Err(err)) = answered {
        return Err(err);
    }

    let _ = timeout(limit, connection.closed()).await;

    Ok(())
}

#[derive(Debug, Default)]
pub(crate) struct Gens {
    given: HashMap<(NodeId, Change), u64>,
    generation: u64,
}

impl Gens {
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn bump(&mut self) {
        self.generation += 1;
    }

    pub(crate) fn given(&self, node: NodeId, join: Change, generation: u64) -> bool {
        self.given.get(&(node, join)) == Some(&generation)
    }

    pub(crate) fn mark(&mut self, node: NodeId, join: Change, generation: u64) {
        let given = self.given.entry((node, join)).or_default();
        *given = (*given).max(generation);
    }

    pub(crate) fn keep_members(&mut self, members: &HashMap<NodeId, Change>) {
        self.given
            .retain(|(node, join), _| members.get(node) == Some(join));
    }

    pub(crate) fn forget(&mut self, node: NodeId) {
        self.given.retain(|(member, _), _| *member != node);
    }

    pub(crate) fn clear(&mut self) {
        self.given.clear();
    }
}

pub(crate) trait Joined {
    fn join(&self) -> Change;
}

pub(crate) fn still_joined<'a, R: Joined>(
    received: &'a BTreeMap<NodeId, R>,
    network: &NetworkStore,
) -> impl Iterator<Item = (NodeId, &'a R)> {
    network
        .members_with_joins()
        .into_iter()
        .filter_map(move |(addr, join)| {
            let node = NodeId::from(addr.id);
            received
                .get(&node)
                .filter(|got| got.join() == join)
                .map(|got| (node, got))
        })
}

pub(crate) fn keep_joined<R: Joined>(
    received: &mut BTreeMap<NodeId, R>,
    members: &HashMap<NodeId, Change>,
) -> bool {
    let before = received.len();
    received.retain(|node, received| members.get(node) == Some(&received.join()));
    received.len() != before
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct StoredJoin {
    stamp: Stamp,
    by: EndpointId,
}

impl StoredJoin {
    pub(crate) fn of(join: Change) -> Self {
        Self {
            stamp: join.stamp,
            by: join.by.into(),
        }
    }

    pub(crate) fn joined(self) -> Change {
        Change {
            stamp: self.stamp,
            by: NodeId::from(self.by),
            status: Status::Joined,
        }
    }
}

pub(crate) struct Accepted {
    pub(crate) remote: NodeId,
    pub(crate) send: SendStream,
    pub(crate) recv: RecvStream,
}

impl Accepted {
    pub(crate) async fn admitted<M: DeserializeOwned + Claim>(
        &mut self,
        network: &NetworkStore,
        connection: &Connection,
    ) -> Result<Option<(M, Change)>, AcceptError> {
        let message = frame::recv(&mut self.recv)
            .await
            .map_err(AcceptError::from_err)?;
        Ok(self.admit(message, network, connection))
    }

    pub(crate) async fn admitted_with_tail<M: DeserializeOwned + Claim, T: DeserializeOwned>(
        &mut self,
        network: &NetworkStore,
        connection: &Connection,
    ) -> Result<Option<((M, Option<T>), Change)>, AcceptError> {
        let message = frame::recv_with_tail(&mut self.recv)
            .await
            .map_err(AcceptError::from_err)?;
        Ok(self.admit(message, network, connection))
    }

    pub(crate) async fn message<M: DeserializeOwned>(&mut self) -> Result<Option<M>, AcceptError> {
        frame::recv(&mut self.recv)
            .await
            .map_err(AcceptError::from_err)
    }

    fn admit<M: Claim>(
        &self,
        message: Option<M>,
        network: &NetworkStore,
        connection: &Connection,
    ) -> Option<(M, Change)> {
        let join = message
            .as_ref()
            .and_then(Claim::claimed)
            .filter(|claimed| network.network_id() == Some(NetworkId::from_bytes(*claimed)))
            .and_then(|_| network.membership(self.remote));
        let admitted = message.zip(join);
        if admitted.is_none() {
            refuse(connection);
        }
        admitted
    }
}

pub(crate) async fn accept_first(connection: &Connection) -> Option<Accepted> {
    let remote = NodeId::from(connection.remote_id());
    let (send, recv) = connection.accept_bi().await.ok()?;
    Some(Accepted { remote, send, recv })
}

pub(crate) trait Exchanged: fmt::Debug + Send + Sync + Sized + 'static {
    const ALPN: &'static [u8];

    fn prune(&self, network: &NetworkStore, members: &HashMap<NodeId, Change>);

    fn gens<R>(&self, read: impl FnOnce(&mut Gens) -> R) -> R;

    fn notify(&self) -> &Notify;

    fn given(&self) -> impl Fn(NodeId, Change) -> bool + Send + '_ {
        let generation = self.gens(|gens| gens.generation());
        move |node, join| self.gens(|gens| gens.given(node, join, generation))
    }

    fn mark_given(&self, node: NodeId, join: Change, generation: u64) {
        self.gens(|gens| gens.mark(node, join, generation));
    }

    fn wait_changed(&self) -> impl Future<Output = ()> + Send {
        self.notify().notified()
    }

    fn give(
        handler: &Exchanger<Self>,
        connection: &Connection,
        node: NodeId,
        network: NetworkId,
        join: Change,
    ) -> impl Future<Output = Option<()>> + Send;

    fn answer(
        handler: &Exchanger<Self>,
        connection: &Connection,
    ) -> impl Future<Output = Result<(), AcceptError>> + Send;
}

#[derive(Debug)]
pub(crate) struct Exchanger<S> {
    pub(crate) network: Arc<NetworkStore>,
    pub(crate) store: Arc<S>,
    endpoint: Endpoint,
    dialled: Dialled,
}

impl<S> Clone for Exchanger<S> {
    fn clone(&self) -> Self {
        Self {
            network: Arc::clone(&self.network),
            store: Arc::clone(&self.store),
            endpoint: self.endpoint.clone(),
            dialled: self.dialled.clone(),
        }
    }
}

impl<S: Exchanged> Exchanger<S> {
    pub(crate) fn new(
        network: Arc<NetworkStore>,
        store: Arc<S>,
        endpoint: Endpoint,
        dialled: Dialled,
    ) -> Self {
        Self {
            network,
            store,
            endpoint,
            dialled,
        }
    }

    pub(crate) async fn share(self) {
        let mut attempts: JoinSet<(NodeId, bool)> = JoinSet::new();
        let mut dialling: HashSet<NodeId> = HashSet::new();
        let mut not_before: HashMap<NodeId, Instant> = HashMap::new();

        loop {
            while let Some(done) = attempts.try_join_next() {
                match done {
                    Ok((node, exchanged)) => {
                        dialling.remove(&node);
                        if !exchanged {
                            not_before.insert(node, Instant::now() + RETRY);
                        }
                    }
                    Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
                    Err(_) => {}
                }
            }

            let members = self.network.members_with_joins();
            let joins: HashMap<NodeId, Change> = members
                .iter()
                .map(|(addr, join)| (NodeId::from(addr.id), *join))
                .collect();
            self.store.prune(&self.network, &joins);
            not_before.retain(|node, _| joins.contains_key(node));

            let now = Instant::now();
            let given = self.store.given();
            for (addr, join) in members {
                let node = NodeId::from(addr.id);
                let waiting = not_before.get(&node).is_some_and(|at| *at > now);
                if waiting || dialling.contains(&node) || given(node, join) {
                    continue;
                }

                dialling.insert(node);
                let me = self.clone();
                attempts.spawn(async move {
                    let exchanged = timeout(EXCHANGE_LIMIT, me.exchange(addr, join))
                        .await
                        .is_ok_and(|done| done.is_some());
                    (node, exchanged)
                });
            }

            tokio::select! {
                () = tokio::time::sleep(TICK) => (),
                () = self.store.wait_changed() => (),
            }
        }
    }

    async fn exchange(&self, member: EndpointAddr, join: Change) -> Option<()> {
        let node = NodeId::from(member.id);
        let network = self.network.network_id()?;

        let connection = key_exchange::connect(&self.endpoint, &self.dialled, member, S::ALPN)
            .await
            .ok()?;
        let done = S::give(self, &connection, node, network, join).await;
        connection.close(CLOSE_DONE, b"done");

        done
    }
}

impl<S: Exchanged> ProtocolHandler for Exchanger<S> {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        answer_within(EXCHANGE_LIMIT, &connection, S::answer(self, &connection)).await
    }
}
