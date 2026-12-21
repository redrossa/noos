use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    future::Future,
    sync::Arc,
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{Connection, ConnectionError, RecvStream, SendStream, VarInt},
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
    test_hold::Exchanges,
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

pub(crate) fn joined_in(
    network: &NetworkStore,
    remote: NodeId,
    claimed: [u8; NetworkId::LEN],
) -> Option<Change> {
    let same_network = network.network_id() == Some(NetworkId::from_bytes(claimed));
    network.membership(remote).filter(|_| same_network)
}

pub(crate) async fn first_message<M: DeserializeOwned>(
    connection: &Connection,
    limit: Duration,
) -> Option<(SendStream, RecvStream, M)> {
    timeout(limit, async {
        let (send, mut recv) = connection.accept_bi().await.ok()?;
        let message = frame::recv(&mut recv).await.ok()??;
        Some((send, recv, message))
    })
    .await
    .ok()
    .flatten()
}

pub(crate) async fn ask<M: Serialize, A: DeserializeOwned>(
    connection: &Connection,
    message: &M,
) -> Option<(SendStream, RecvStream, A)> {
    let (mut send, mut recv) = connection.open_bi().await.ok()?;
    frame::send(&mut send, message).await.ok()?;
    let answer = frame::recv(&mut recv).await.ok()??;
    Some((send, recv, answer))
}

pub(crate) async fn refusal(connection: &Connection, wait: Duration) -> Option<String> {
    let closed = timeout(wait, connection.closed()).await.ok()?;
    match closed {
        ConnectionError::ApplicationClosed(close) if close.error_code == CLOSE_NOT_MEMBER => {
            Some(String::from_utf8_lossy(close.reason.as_ref()).into_owned())
        }
        _ => None,
    }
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
            .and_then(|claimed| joined_in(network, self.remote, claimed));
        let admitted = message.zip(join);
        if admitted.is_none() {
            refuse(connection);
        }
        admitted
    }
}

pub(crate) fn stored_members<R: Joined, M>(
    received: &BTreeMap<NodeId, R>,
    member: impl Fn(EndpointId, StoredJoin, &R) -> M,
) -> Vec<M> {
    received
        .iter()
        .map(|(node, received)| member((*node).into(), StoredJoin::of(received.join()), received))
        .collect()
}

pub(crate) async fn accept_first(connection: &Connection) -> Option<Accepted> {
    let remote = NodeId::from(connection.remote_id());
    let (send, recv) = connection.accept_bi().await.ok()?;
    Some(Accepted { remote, send, recv })
}

#[derive(Debug, Default)]
pub(crate) struct Dialling {
    attempts: JoinSet<(NodeId, bool)>,
    nodes: HashSet<NodeId>,
}

impl Dialling {
    pub(crate) fn finished(&mut self) -> Vec<(NodeId, bool)> {
        let mut finished = Vec::new();
        while let Some(done) = self.attempts.try_join_next() {
            match done {
                Ok((node, exchanged)) => {
                    self.nodes.remove(&node);
                    finished.push((node, exchanged));
                }
                Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
                Err(_) => {}
            }
        }
        finished
    }

    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    pub(crate) fn has(&self, node: NodeId) -> bool {
        self.nodes.contains(&node)
    }

    pub(crate) fn dial(
        &mut self,
        node: NodeId,
        exchange: impl Future<Output = bool> + Send + 'static,
    ) {
        self.nodes.insert(node);
        self.attempts.spawn(async move {
            let exchanged = timeout(EXCHANGE_LIMIT, exchange)
                .await
                .is_ok_and(|done| done);
            (node, exchanged)
        });
    }
}

pub(crate) trait Exchanged: fmt::Debug + Send + Sync + Sized + 'static {
    const ALPN: &'static [u8];

    fn prune(&self, _network: &NetworkStore, _members: &HashMap<NodeId, Change>) {}

    fn gens<R>(&self, read: impl FnOnce(&mut Gens) -> R) -> R;

    fn notify(&self) -> &Notify;

    fn report(&self, _exchanges: Exchanges) {}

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
        let mut dialling = Dialling::default();
        let mut not_before: HashMap<NodeId, Instant> = HashMap::new();

        loop {
            for (node, exchanged) in dialling.finished() {
                if !exchanged {
                    not_before.insert(node, Instant::now() + RETRY);
                }
            }

            let members = self.network.members_with_joins();
            let joins: HashMap<NodeId, Change> = members
                .iter()
                .map(|(addr, join)| (NodeId::from(addr.id), *join))
                .collect();
            self.store.gens(|gens| gens.keep_members(&joins));
            self.store.prune(&self.network, &joins);
            not_before.retain(|node, _| joins.contains_key(node));

            let now = Instant::now();
            let given = self.store.given();
            let count = members.len();
            let ungiven = members
                .iter()
                .filter(|(addr, join)| !given(NodeId::from(addr.id), *join))
                .count();
            for (addr, join) in members {
                let node = NodeId::from(addr.id);
                let waiting = not_before.get(&node).is_some_and(|at| *at > now);
                if waiting || dialling.has(node) || given(node, join) {
                    continue;
                }

                let me = self.clone();
                dialling.dial(node, async move { me.exchange(addr, join).await.is_some() });
            }
            self.store.report(Exchanges {
                members: count,
                dialling: dialling.len(),
                ungiven,
            });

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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dialling_counts_the_dials_not_yet_finished() {
        let mut dialling = Dialling::default();
        assert_eq!(dialling.len(), 0);

        dialling.dial(NodeId::seeded(1), std::future::pending());
        dialling.dial(NodeId::seeded(2), async { true });
        assert_eq!(dialling.len(), 2);

        let finished = timeout(EXCHANGE_LIMIT, async {
            loop {
                let finished = dialling.finished();
                if !finished.is_empty() {
                    return finished;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the dial that ends finishes");
        assert_eq!(finished, vec![(NodeId::seeded(2), true)]);
        assert_eq!(dialling.len(), 1);
    }
}
