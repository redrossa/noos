//! How members give each other their usage, and what a node keeps of it.
//!
//! # The problem
//!
//! `noos resources` shows how busy every member is right now, but a node can only measure
//! its own machine. Hardware stays the same while a node runs, so members exchange it once;
//! usage changes all the time, so each node measures it every [`EVERY`] and gives it to its
//! members as soon as it has, and a node shows what a member gave only while it is recent.
//!
//! # Who gives what to whom
//!
//! As with hardware: a member's usage comes only from that member, on a connection iroh
//! authenticated as it, and the message names no node. A node gives its usage only to the
//! nodes its record lists as members, by dialling them, and takes a member's only from a node
//! its record lists, on a connection that claims its own network.
//!
//! # The protocol
//!
//! `noos/usage/1`, apart from the other protocols so that a node on noos 0.1.11 or earlier,
//! which does not speak it, simply refuses the dial and nothing else changes for it:
//!
//! ```text
//! dialler                                answerer
//! Usage { network, usage }         ->    stores it, the dialler being a member, then
//!                                  <-    Ack
//! ```
//!
//! An answerer that does not take it closes the connection with a reason, and sends
//! nothing.
//!
//! # When it happens
//!
//! A node measures its usage [`EVERY`] 10 seconds, starting 10 seconds after it starts:
//! how busy its CPUs are is a share of the time between two measurements, so before the first
//! one nothing is known. Right after each measurement it dials every member at once, each
//! within [`GIVE_LIMIT`], so a member that can be reached has it within seconds, well inside
//! the 15 the criteria allow. One that can't is given the next one.
//!
//! # What is kept
//!
//! Each member's latest usage, in memory only, with when it arrived. It is shown for
//! [`KEPT_FOR`] after that, which is three measurements: a member that stops, or can't be
//! reached, is shown with its usage unknown from then on, and with the hardware it last gave.
//! Leaving forgets every member's.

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

/// The ALPN members give each other their usage on.
pub(crate) const USAGE_ALPN: &[u8] = b"noos/usage/1";

/// How often a node measures its usage, and gives it to its members.
const EVERY: Duration = Duration::from_secs(10);

/// How long a member's usage is shown after it arrived.
const KEPT_FOR: Duration = Duration::from_secs(30);

/// How long giving one member this node's usage may take, the dial included: what a member
/// that is not there costs.
const GIVE_LIMIT: Duration = Duration::from_secs(4);

/// Why a node closed a usage connection: the dialler is not a member of its network.
const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// The reason sent with [`CLOSE_NOT_MEMBER`].
const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// Why a node hung up on a usage connection: it is over.
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// A message on `noos/usage/1`.
#[derive(Debug, Serialize, Deserialize)]
enum UsageMessage {
    /// What the dialler sends: the network it claims to be a member of, and its usage.
    Usage {
        network: [u8; NetworkId::LEN],
        usage: Usage,
    },
    /// "I stored it."
    Ack,
}

/// This node's usage, and what each member last gave it.
#[derive(Debug, Default)]
pub(crate) struct UsageStore {
    kept: Mutex<Kept>,
}

#[derive(Debug, Default)]
struct Kept {
    /// This node's own, as it last measured it: unknown until it first does.
    own: Usage,
    /// What each member last gave, and when it arrived.
    received: HashMap<NodeId, (Usage, Instant)>,
}

impl UsageStore {
    /// This node's own usage, as it last measured it.
    pub(crate) fn own(&self) -> Usage {
        self.lock().own.clone()
    }

    fn set_own(&self, usage: Usage) {
        self.lock().own = usage;
    }

    /// Keep `usage`, which `node` just gave.
    fn receive(&self, node: NodeId, usage: Usage) {
        self.lock().received.insert(node, (usage, Instant::now()));
    }

    /// Every member in `network`, by node ID, with the usage it gave in the last
    /// [`KEPT_FOR`], or an unknown one.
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
                    .map(|(usage, _)| usage.clone())
                    .unwrap_or_default();
                (node, usage)
            })
            .collect();
        members.sort_by_key(|(node, _)| *node);
        members
    }

    /// Forget what any node that is not one of `members` gave, and anything too old to show.
    fn prune(&self, members: &HashSet<NodeId>) {
        let now = Instant::now();
        self.lock().received.retain(|node, (_, at)| {
            members.contains(node) && now.saturating_duration_since(*at) <= KEPT_FOR
        });
    }

    /// Forget every member's usage: what leaving does.
    pub(crate) fn forget_all(&self) {
        self.lock().received.clear();
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("usage store lock")
    }
}

/// `noos/usage/1`, both ways: it answers members that give this node their usage, and it is
/// what measures this node's and gives it to its members.
#[derive(Debug, Clone)]
pub(crate) struct UsageHandler {
    network: Arc<NetworkStore>,
    usage: Arc<UsageStore>,
    endpoint: Endpoint,
    /// The members `endpoint` has dialled: see [`key_exchange::connect`].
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

    /// Measure this node's usage with `meter` every [`EVERY`], and give each measurement to
    /// every member, for as long as this node runs: see [when it
    /// happens](self#when-it-happens).
    pub(crate) async fn share(self, mut meter: Meter) {
        // From when the meter started, which is as the node started: 10 seconds of CPU time
        // is what the first measurement covers, however long the start took.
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

    /// Dial `member` and give it `usage`. `None` when that did not finish.
    async fn give(&self, member: EndpointAddr, network: NetworkId, usage: Usage) -> Option<()> {
        let connection = key_exchange::connect(&self.endpoint, &self.dialled, member, USAGE_ALPN)
            .await
            .ok()?;
        let given = Self::send(&connection, network, usage).await;
        connection.close(CLOSE_DONE, b"done");
        given
    }

    /// The dialler's half of [the protocol](self#the-protocol).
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

    /// The answerer's half of [the protocol](self#the-protocol).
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

        // Held until the dialler hangs up, which it does once it has the answer: closing
        // first is how an answer that was sent turns into one that never arrived.
        let _ = timeout(GIVE_LIMIT, connection.closed()).await;

        Ok(())
    }
}
