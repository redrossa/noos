use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr,
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use tokio::{
    task::JoinSet,
    time::{Instant, MissedTickBehavior, timeout},
};

use crate::{
    NetworkId, NodeId, Usage,
    exchange::{CLOSE_DONE, Claim, accept_first, answer_within},
    frame,
    key_exchange::{self, Dialled},
    network_store::NetworkStore,
    probe::Meter,
};

pub(crate) const USAGE_ALPN: &[u8] = b"noos/usage/1";

const EVERY: Duration = Duration::from_secs(10);

const KEPT_FOR: Duration = Duration::from_secs(30);

const GIVE_LIMIT: Duration = Duration::from_secs(4);

#[derive(Debug, Serialize, Deserialize)]
enum UsageMessage {
    Usage {
        network: [u8; NetworkId::LEN],
        usage: Usage,
    },
    Ack,
}

impl Claim for UsageMessage {
    fn claimed(&self) -> Option<[u8; NetworkId::LEN]> {
        match self {
            UsageMessage::Usage { network, .. } => Some(*network),
            UsageMessage::Ack => None,
        }
    }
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
        let Some(mut accepted) = accept_first(connection).await else {
            return Ok(());
        };
        let Some((UsageMessage::Usage { usage, .. }, _)) =
            accepted.admitted(&self.network, connection).await?
        else {
            return Ok(());
        };
        self.usage.receive(accepted.remote, usage);

        frame::send(&mut accepted.send, &UsageMessage::Ack)
            .await
            .map_err(AcceptError::from_err)?;
        accepted.send.finish()?;

        Ok(())
    }
}

impl ProtocolHandler for UsageHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        answer_within(GIVE_LIMIT, &connection, self.answer(&connection)).await
    }
}
