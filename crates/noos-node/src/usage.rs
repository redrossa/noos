use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{Connection, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use tokio::{
    task::JoinSet,
    time::{Instant, MissedTickBehavior, timeout},
};

use crate::{
    NetworkId, NodeId, Usage, frame,
    key_exchange::{self, Dialled},
    network_store::NetworkStore,
    probe::Meter,
};

pub(crate) const USAGE_ALPN: &[u8] = b"noos/usage/1";

const EVERY: Duration = Duration::from_secs(10);

const KEPT_FOR: Duration = Duration::from_secs(30);

const GIVE_LIMIT: Duration = Duration::from_secs(4);

const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

const CLOSE_DONE: VarInt = VarInt::from_u32(0);

#[derive(Debug, Serialize, Deserialize)]
enum UsageMessage {
    Usage {
        network: [u8; NetworkId::LEN],
        usage: Usage,
    },
    Ack,
}

#[derive(Debug, Default)]
pub(crate) struct UsageStore {
    kept: Mutex<Kept>,
}

#[derive(Debug, Default)]
struct Kept {
    own: Usage,
    received: HashMap<NodeId, (Usage, Instant)>,
}

impl UsageStore {
    pub(crate) fn own(&self) -> Usage {
        self.lock().own.clone()
    }

    fn set_own(&self, usage: Usage) {
        self.lock().own = usage;
    }

    fn receive(&self, node: NodeId, usage: Usage) {
        self.lock().received.insert(node, (usage, Instant::now()));
    }

    pub(crate) fn report(&self, network: &NetworkStore) -> Vec<(NodeId, Usage)> {
        let kept = self.lock();
        let now = Instant::now();
        let mut members: Vec<(NodeId, Usage)> = network
            .members_with_joins()
            .into_iter()
            .map(|(addr, _)| {
                let node = NodeId::from(addr.id);
                let usage = kept
                    .received
                    .get(&node)
                    .filter(|(_, at)| now.saturating_duration_since(*at) <= KEPT_FOR)
                    .map_or_default(|(usage, _)| usage.clone());
                (node, usage)
            })
            .collect();
        members.sort_by_key(|(node, _)| *node);
        members
    }

    fn prune(&self, members: &HashSet<NodeId>) {
        let now = Instant::now();
        self.lock().received.retain(|node, (_, at)| {
            members.contains(node) && now.saturating_duration_since(*at) <= KEPT_FOR
        });
    }

    pub(crate) fn forget_all(&self) {
        self.lock().received.clear();
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("usage store lock")
    }
}

#[derive(Debug, Clone)]
pub(crate) struct UsageHandler {
    network: Arc<NetworkStore>,
    usage: Arc<UsageStore>,
    endpoint: Endpoint,
    dialled: Dialled,
}

impl UsageHandler {
    pub(crate) fn new(
        network: Arc<NetworkStore>,
        usage: Arc<UsageStore>,
        endpoint: Endpoint,
        dialled: Dialled,
    ) -> Self {
        Self {
            network,
            usage,
            endpoint,
            dialled,
        }
    }

    pub(crate) async fn share(self, mut meter: Meter) {
        let mut ticks = tokio::time::interval_at(meter.since() + EVERY, EVERY);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut giving: JoinSet<()> = JoinSet::new();

        loop {
            ticks.tick().await;
            while let Some(done) = giving.try_join_next() {
                if let Err(err) = done
                    && err.is_panic()
                {
                    std::panic::resume_unwind(err.into_panic());
                }
            }

            let usage = meter.measure().await;
            self.usage.set_own(usage.clone());

            let members = self.network.members_with_joins();
            let ids: HashSet<NodeId> = members
                .iter()
                .map(|(addr, _)| NodeId::from(addr.id))
                .collect();
            self.usage.prune(&ids);
            let Some(network) = self.network.network_id() else {
                continue;
            };

            for (addr, _) in members {
                let me = self.clone();
                let usage = usage.clone();
                giving.spawn(async move {
                    let _ = timeout(GIVE_LIMIT, me.give(addr, network, usage)).await;
                });
            }
        }
    }

    async fn give(&self, member: EndpointAddr, network: NetworkId, usage: Usage) -> Option<()> {
        let connection = key_exchange::connect(&self.endpoint, &self.dialled, member, USAGE_ALPN)
            .await
            .ok()?;
        let given = Self::send(&connection, network, usage).await;
        connection.close(CLOSE_DONE, b"done");
        given
    }

    async fn send(connection: &Connection, network: NetworkId, usage: Usage) -> Option<()> {
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        let message = UsageMessage::Usage {
            network: *network.as_bytes(),
            usage,
        };
        frame::send(&mut send, &message).await.ok()?;
        send.finish().ok()?;

        let Some(UsageMessage::Ack) = frame::recv(&mut recv).await.ok()? else {
            return None;
        };
        Some(())
    }

    async fn answer(&self, connection: &Connection) -> Result<(), AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        let Ok((mut send, mut recv)) = connection.accept_bi().await else {
            return Ok(());
        };
        let message = frame::recv(&mut recv)
            .await
            .map_err(AcceptError::from_err)?;
        let Some(UsageMessage::Usage { network, usage }) = message else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };

        let same_network = self.network.network_id() == Some(NetworkId::from_bytes(network));
        if !same_network || self.network.membership(remote).is_none() {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        }
        self.usage.receive(remote, usage);

        frame::send(&mut send, &UsageMessage::Ack)
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;

        Ok(())
    }
}

impl ProtocolHandler for UsageHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let answered = timeout(GIVE_LIMIT, self.answer(&connection)).await;
        if let Ok(Err(err)) = answered {
            return Err(err);
        }

        let _ = timeout(GIVE_LIMIT, connection.closed()).await;

        Ok(())
    }
}
