use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{Connection, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::Notify,
    task::JoinSet,
    time::{Instant, timeout},
};

use crate::{
    NetworkId, NodeId, Result,
    connections::Connections,
    frame,
    key_exchange::{self, Dialled},
    network_store::{NetworkStore, Removal},
    resources::HardwareStore,
};

pub(crate) const REMOVALS_ALPN: &[u8] = b"noos/removals/1";

const TICK: Duration = Duration::from_secs(1);

const RETRY: Duration = Duration::from_secs(2);

const RETRY_LIMIT: Duration = Duration::from_secs(8);

const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

pub(crate) const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

pub(crate) const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

const CLOSE_DONE: VarInt = VarInt::from_u32(0);

#[derive(Debug, Serialize, Deserialize)]
enum RemovalsMessage {
    Removals {
        network: [u8; NetworkId::LEN],
        removed: Vec<EndpointId>,
    },
}

#[derive(Debug, Default)]
struct Given {
    sets: HashMap<NodeId, (NetworkId, usize)>,
}

#[derive(Debug, Clone)]
pub(crate) struct RemovalsHandler {
    store: Arc<NetworkStore>,
    hardware: Arc<HardwareStore>,
    connections: Connections,
    endpoint: Endpoint,
    dialled: Dialled,
    grown: Arc<Notify>,
    given: Arc<Mutex<Given>>,
}

impl RemovalsHandler {
    pub(crate) fn new(
        store: Arc<NetworkStore>,
        hardware: Arc<HardwareStore>,
        connections: Connections,
        endpoint: Endpoint,
        dialled: Dialled,
    ) -> Self {
        Self {
            store,
            hardware,
            connections,
            endpoint,
            dialled,
            grown: Arc::new(Notify::new()),
            given: Arc::new(Mutex::new(Given::default())),
        }
    }

    pub(crate) fn remove(&self, node: NodeId) -> Result<Removal> {
        let removal = self.store.remove(node)?;
        if removal == Removal::Removed {
            self.removed(&[node]);
        }

        Ok(removal)
    }

    fn learn(
        &self,
        network: NetworkId,
        from: NodeId,
        removed: &[EndpointId],
    ) -> Result<Option<()>> {
        let removed: Vec<NodeId> = removed.iter().copied().map(NodeId::from).collect();
        let Some(learned) = self.store.learn_removals(network, from, &removed)? else {
            return Ok(None);
        };
        if !learned.is_empty() {
            self.removed(&learned);
        }

        Ok(Some(()))
    }

    fn removed(&self, nodes: &[NodeId]) {
        for node in nodes {
            self.connections
                .refuse(*node, CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            self.hardware.forget(*node);
        }
        self.grown.notify_one();
    }

    fn gave(&self, node: NodeId, network: NetworkId, size: usize) {
        self.lock().sets.insert(node, (network, size));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Given> {
        self.given
            .lock()
            .expect("the removals given are not poisoned")
    }

    pub(crate) async fn share(self) {
        let mut attempts: JoinSet<(NodeId, bool)> = JoinSet::new();
        let mut dialling: HashSet<NodeId> = HashSet::new();
        let mut retry: HashMap<NodeId, (Instant, Duration)> = HashMap::new();

        loop {
            while let Some(done) = attempts.try_join_next() {
                match done {
                    Ok((node, exchanged)) => {
                        dialling.remove(&node);
                        if exchanged {
                            retry.remove(&node);
                        } else {
                            let wait = retry
                                .get(&node)
                                .map_or(RETRY, |(_, waited)| (*waited * 2).min(RETRY_LIMIT));
                            retry.insert(node, (Instant::now() + wait, wait));
                        }
                    }
                    Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
                    Err(_) => {}
                }
            }

            let members = self.store.members_to_sync();
            let current = self.store.removals();
            let listed: HashSet<NodeId> =
                members.iter().map(|addr| NodeId::from(addr.id)).collect();
            retry.retain(|node, _| listed.contains(node));
            self.lock().sets.retain(|node, _| listed.contains(node));

            if let Some((network, removed)) = current {
                let now = Instant::now();
                for addr in members {
                    let node = NodeId::from(addr.id);
                    let waiting = retry.get(&node).is_some_and(|(at, _)| *at > now);
                    let given = self.lock().sets.get(&node) == Some(&(network, removed.len()));
                    if waiting || given || dialling.contains(&node) {
                        continue;
                    }

                    dialling.insert(node);
                    let me = self.clone();
                    attempts.spawn(async move {
                        let exchanged = timeout(EXCHANGE_LIMIT, me.exchange(addr))
                            .await
                            .is_ok_and(|done| done);
                        (node, exchanged)
                    });
                }
            }

            tokio::select! {
                () = tokio::time::sleep(TICK) => (),
                () = self.grown.notified() => (),
            }
        }
    }

    async fn exchange(&self, member: EndpointAddr) -> bool {
        let node = NodeId::from(member.id);
        let Some((network, removed)) = self.store.removals() else {
            return false;
        };

        let Ok(connection) =
            key_exchange::connect(&self.endpoint, &self.dialled, member, REMOVALS_ALPN).await
        else {
            return false;
        };
        let offered = removed.len();
        let done = self.ask(&connection, node, network, removed).await;
        let refused = !done && refused(&connection);
        connection.close(CLOSE_DONE, b"done");

        if refused {
            self.gave(node, network, offered);
            return true;
        }

        done
    }

    async fn ask(
        &self,
        connection: &Connection,
        node: NodeId,
        network: NetworkId,
        removed: Vec<NodeId>,
    ) -> bool {
        let given = RemovalsMessage::Removals {
            network: *network.as_bytes(),
            removed: removed.iter().copied().map(EndpointId::from).collect(),
        };

        let answered = async {
            let (mut send, mut recv) = connection.open_bi().await.ok()?;
            frame::send(&mut send, &given).await.ok()?;
            send.finish().ok()?;
            frame::recv::<_, RemovalsMessage>(&mut recv).await.ok()?
        };
        let Some(RemovalsMessage::Removals {
            network: theirs,
            removed: answer,
        }) = answered.await
        else {
            return false;
        };
        if theirs != *network.as_bytes() {
            return false;
        }

        match self.learn(network, node, &answer) {
            Ok(Some(())) => {}
            Ok(None) | Err(_) => return false,
        }
        let this_node = NodeId::from(self.endpoint.id());
        let held: BTreeSet<NodeId> = removed
            .into_iter()
            .chain(answer.into_iter().map(NodeId::from))
            .filter(|removed| *removed != this_node)
            .collect();
        self.gave(node, network, held.len());

        true
    }

    async fn answer(&self, connection: &Connection) -> Result<(), AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        let Ok((mut send, mut recv)) = connection.accept_bi().await else {
            return Ok(());
        };
        let Some(RemovalsMessage::Removals { network, removed }) = frame::recv(&mut recv)
            .await
            .map_err(AcceptError::from_err)?
        else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };
        let network = NetworkId::from_bytes(network);

        let taken = self
            .learn(network, remote, &removed)
            .map_err(AcceptError::from_err)?;
        let ours = self.store.removals().filter(|(ours, _)| *ours == network);
        let (Some(()), Some((_, ours))) = (taken, ours) else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };

        let size = ours.len();
        let answer = RemovalsMessage::Removals {
            network: *network.as_bytes(),
            removed: ours.into_iter().map(EndpointId::from).collect(),
        };
        frame::send(&mut send, &answer)
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;
        self.gave(remote, network, size);

        Ok(())
    }
}

impl ProtocolHandler for RemovalsHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let answered = timeout(EXCHANGE_LIMIT, self.answer(&connection)).await;
        if let Ok(Err(err)) = answered {
            return Err(err);
        }

        let _ = timeout(EXCHANGE_LIMIT, connection.closed()).await;

        Ok(())
    }
}

fn refused(connection: &Connection) -> bool {
    matches!(
        connection.close_reason(),
        Some(iroh::endpoint::ConnectionError::ApplicationClosed(close))
            if close.error_code == CLOSE_NOT_MEMBER
    )
}

#[cfg(test)]
mod tests {
    use iroh::{
        endpoint::{PortmapperConfig, presets},
        protocol::Router,
    };
    use tempfile::TempDir;

    use super::*;
    use crate::membership::Entry;

    async fn endpoint() -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .portmapper_config(PortmapperConfig::Disabled)
            .bind()
            .await
            .expect("bind an endpoint")
    }

    #[derive(Debug, Clone)]
    struct GrowsTheDiallersSet {
        dialler: RemovalsHandler,
        grow: NodeId,
    }

    impl ProtocolHandler for GrowsTheDiallersSet {
        async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
            let (mut send, mut recv) = connection.accept_bi().await?;
            let Some(RemovalsMessage::Removals { network, removed }) = frame::recv(&mut recv)
                .await
                .map_err(AcceptError::from_err)?
            else {
                return Ok(());
            };

            self.dialler
                .remove(self.grow)
                .map_err(AcceptError::from_err)?;

            frame::send(&mut send, &RemovalsMessage::Removals { network, removed })
                .await
                .map_err(AcceptError::from_err)?;
            send.finish()?;
            let _ = connection.closed().await;

            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_set_that_grows_during_an_exchange_is_given_again() {
        let dir = TempDir::new().expect("a temp dir");
        let this = endpoint().await;
        let member = endpoint().await;
        let other = NodeId::from(iroh::SecretKey::from_bytes(&[3; 32]).public());

        let store = Arc::new(
            NetworkStore::open(dir.path().join("network.json"), NodeId::from(this.id()))
                .expect("open a record"),
        );
        let network = NetworkId::generate();
        let entries = [
            Entry::joined(member.addr(), 1, NodeId::from(this.id())),
            Entry::joined(EndpointAddr::new(other.into()), 2, NodeId::from(this.id())),
        ];
        store
            .record_join(network, 2, &entries)
            .expect("a network with two members");

        let handler = RemovalsHandler::new(
            Arc::clone(&store),
            Arc::new(HardwareStore::open(dir.path().join("resources.json"))),
            Connections::new(Duration::from_secs(30)),
            this.clone(),
            Dialled::default(),
        );
        let router = Router::builder(member.clone())
            .accept(
                REMOVALS_ALPN,
                GrowsTheDiallersSet {
                    dialler: handler.clone(),
                    grow: other,
                },
            )
            .spawn();

        assert!(
            handler.exchange(member.addr()).await,
            "the exchange is over"
        );

        let member_id = NodeId::from(member.id());
        assert_eq!(
            store.removals(),
            Some((network, vec![other])),
            "the set grew during the exchange",
        );
        assert_eq!(
            handler.lock().sets.get(&member_id),
            Some(&(network, 0)),
            "the member holds the empty set it was given, so it is dialled again",
        );

        let _ = router.shutdown().await;
        this.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn removing_a_member_forgets_its_hardware() {
        let dir = TempDir::new().expect("a temp dir");
        let this = endpoint().await;
        let this_id = NodeId::from(this.id());
        let gone = NodeId::from(iroh::SecretKey::from_bytes(&[4; 32]).public());
        let kept = NodeId::from(iroh::SecretKey::from_bytes(&[5; 32]).public());

        let store = Arc::new(
            NetworkStore::open(dir.path().join("network.json"), this_id).expect("open a record"),
        );
        let network = NetworkId::generate();
        let entries = [
            Entry::joined(EndpointAddr::new(gone.into()), 1, this_id),
            Entry::joined(EndpointAddr::new(kept.into()), 1, this_id),
        ];
        store
            .record_join(network, 1, &entries)
            .expect("a network with two members");

        let resources = dir.path().join("resources.json");
        let hardware = Arc::new(HardwareStore::open(resources.clone()));
        for member in [gone, kept] {
            hardware.receive(
                member,
                crate::membership::Change {
                    stamp: 1,
                    by: this_id,
                    status: crate::membership::Status::Joined,
                },
                crate::resources::tests::bare_hardware(),
            );
        }

        let handler = RemovalsHandler::new(
            Arc::clone(&store),
            Arc::clone(&hardware),
            Connections::new(Duration::from_secs(30)),
            this.clone(),
            Dialled::default(),
        );
        assert_eq!(handler.remove(gone).expect("remove"), Removal::Removed);

        assert_eq!(hardware.kept(), [kept]);
        assert_eq!(
            HardwareStore::open(resources).kept(),
            [kept],
            "resources.json no longer holds the removed member",
        );

        this.close().await;
    }
}
