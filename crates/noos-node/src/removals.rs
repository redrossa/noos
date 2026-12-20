//! How members pass on the nodes removed from their network.
//!
//! # The problem
//!
//! `noos remove` on one member removes a node from the whole network: every other member has
//! to learn of it, including members that were offline when it happened, and members that
//! only ever meet the members that heard of it. And the removed node must not be able to undo
//! it: a removal is permanent for its node ID, so it can't be a change with a stamp, which a
//! later join would beat.
//!
//! # What travels
//!
//! A node keeps every removal it knows of as a set of node IDs
//! ([removals](crate::network_store#removals)). The set only grows, so two members that give
//! each other theirs end up with the same one, their union, whatever order removals reached
//! them in.
//!
//! A node takes a set only from a node it lists as a member of the same network, on a
//! connection iroh authenticated as that member, and gives its own only to such a member. So a
//! removed node is never told, and nothing it says is taken:
//!
//! ```text
//! A removes B, B removes A, and C reaches both
//!
//! C hears from A first:  C: removed {B}     C refuses B, so never takes B's {A}
//! D hears from B first:  D: removed {A}     D refuses A
//! C and D meet:          C, D: removed {A, B}
//! ```
//!
//! # The protocol
//!
//! `noos/removals/1`, apart from the member protocol so that a node on noos 0.1.9, which
//! doesn't speak it, refuses the dial and nothing else changes for it: it keeps listing the
//! removed node, as a node on that version would.
//!
//! ```text
//! dialler                                   answerer
//! Removals { network, removed }       ->    keeps them, if the dialler is a member
//!                                     <-    Removals { network, removed }    its set, merged
//! keeps them, if the answerer is still a member
//! ```
//!
//! An answerer that doesn't take the dialler as a member of that network closes the connection
//! with a reason instead, and gives nothing.
//!
//! # When it happens
//!
//! A node gives its set to each member it hasn't given this set to yet in this run: every
//! member as it starts, a member that just became one, and every member whenever its set grows,
//! straight away. A member it can't reach is tried again after [`RETRY`], then twice as long
//! each time, up to [`RETRY_LIMIT`]: so two members that become able to reach each other
//! exchange within seconds, and a member that learns of a removal passes it on as soon as it
//! does.
//!
//! # What a removal does
//!
//! A node that removes a member, or learns that one was removed, stops listing it: in its
//! network, in its resources, as a member to dial or to answer. It hangs up on any connection
//! it holds to it, with the reason a node gives a stranger, and forgets the hardware it gave.
//! The member's entry is kept as it was, which is how a removal beats a record on noos 0.1.9
//! that still lists the node: the entry can say what it likes, the removal keeps it out.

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

/// The ALPN members give each other their removals on.
pub(crate) const REMOVALS_ALPN: &[u8] = b"noos/removals/1";

/// How often a node looks for a member to give its removals to, when nothing woke it sooner.
const TICK: Duration = Duration::from_secs(1);

/// How long a node waits before it tries again a member it couldn't reach.
const RETRY: Duration = Duration::from_secs(2);

/// The longest a node waits before it tries again a member it couldn't reach, however many
/// times it couldn't.
const RETRY_LIMIT: Duration = Duration::from_secs(8);

/// How long one exchange may take, the dial included.
const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

/// Why a node closed a `noos/removals/1` connection: the dialler is not a member of its
/// network. The same code and words as the member protocol's refusal.
pub(crate) const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// The reason sent with [`CLOSE_NOT_MEMBER`].
pub(crate) const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// Why a node hung up on a connection it dialled, once the exchange was over.
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// A message on `noos/removals/1`.
#[derive(Debug, Serialize, Deserialize)]
enum RemovalsMessage {
    /// "In this network, these nodes were removed": every one the sender knows of.
    Removals {
        /// The network the sender is in, as its exact bytes.
        network: [u8; NetworkId::LEN],
        /// The nodes removed from it.
        removed: Vec<EndpointId>,
    },
}

/// What a node gave each member, and when to try a member again.
#[derive(Debug, Default)]
struct Given {
    /// Per member, the network and the size of the set it was last given in this run. The set
    /// only grows within a network, so its size says which set it was.
    sets: HashMap<NodeId, (NetworkId, usize)>,
}

/// `noos/removals/1`, both ways, and what a removal does to this node.
#[derive(Debug, Clone)]
pub(crate) struct RemovalsHandler {
    store: Arc<NetworkStore>,
    hardware: Arc<HardwareStore>,
    connections: Connections,
    endpoint: Endpoint,
    /// The members `endpoint` has dialled: see [`key_exchange::connect`].
    dialled: Dialled,
    /// Woken whenever this node's set grows, so it gives it on straight away.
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

    /// Remove `node` from this node's network: what `noos remove` asks for. See
    /// [`NetworkStore::remove`] for what it refuses.
    pub(crate) fn remove(&self, node: NodeId) -> Result<Removal> {
        let removal = self.store.remove(node)?;
        if removal == Removal::Removed {
            self.removed(&[node]);
        }

        Ok(removal)
    }

    /// Keep the removals `from` gave for `network`, and act on the new ones: `None` when
    /// `from` is not a member to take them from.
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

    /// What this node does once `nodes` are removed: hang up on them, forget their hardware,
    /// and give the grown set on.
    fn removed(&self, nodes: &[NodeId]) {
        for node in nodes {
            self.connections
                .refuse(*node, CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            self.hardware.forget(*node);
        }
        self.grown.notify_one();
    }

    /// Note that `node` was given this node's set of `size` removals in `network`.
    fn gave(&self, node: NodeId, network: NetworkId, size: usize) {
        self.lock().sets.insert(node, (network, size));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Given> {
        self.given
            .lock()
            .expect("the removals given are not poisoned")
    }

    /// Give this node's removals to every member that hasn't had them, for as long as this node
    /// runs: see [when it happens](self#when-it-happens).
    pub(crate) async fn share(self) {
        let mut attempts: JoinSet<(NodeId, bool)> = JoinSet::new();
        let mut dialling: HashSet<NodeId> = HashSet::new();
        // Per member that couldn't be reached: when to try it again, and how long it waited.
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

    /// Dial `member` and exchange removals with it. Whether the exchange is over: given and
    /// taken, or refused by a member that doesn't take this node, which nothing but a change
    /// will make it take.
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
            // Not until this node has more to give than it offered: the member dials this node
            // once it takes it as one. The set offered, not the set now, because the set may
            // have grown during the exchange, and the member must be dialled for that.
            self.gave(node, network, offered);
            return true;
        }

        done
    }

    /// The dialler's half: give this node's set, then take the member's.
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
            // Not a member any more, or the record could not be written.
            Ok(None) | Err(_) => return false,
        }
        // What the member holds now: what it was given and what it answered with. Not this
        // node's set read again, which may have grown during the exchange: then its size differs,
        // and the member is dialled again for what it missed.
        let this_node = NodeId::from(self.endpoint.id());
        let held: BTreeSet<NodeId> = removed
            .into_iter()
            .chain(answer.into_iter().map(NodeId::from))
            .filter(|removed| *removed != this_node)
            .collect();
        self.gave(node, network, held.len());

        true
    }

    /// The answerer's half: take the dialler's set if it is a member, then give the merged one.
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

        // Held until the dialler hangs up, which it does once it has the answer: closing
        // first is how an answer that was sent turns into one that never arrived.
        let _ = timeout(EXCHANGE_LIMIT, connection.closed()).await;

        Ok(())
    }
}

/// Whether the member closed `connection` because it doesn't take this node as a member.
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

    /// An endpoint on this machine only, as a node in local-only mode binds.
    async fn endpoint() -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .portmapper_config(PortmapperConfig::Disabled)
            .bind()
            .await
            .expect("bind an endpoint")
    }

    /// A member that, once it has the dialler's set, makes the dialler remove `grow` before it
    /// answers with that same set: the dialler's set grows while the exchange is in flight.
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

    /// A set that grows during an exchange is not counted as given: the member is recorded with
    /// the set it holds, so the next round dials it again with the grown one.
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

    /// Removing a member forgets the hardware it gave, in memory and in `resources.json`, at
    /// once: before the resources loop would prune it for no longer being a member.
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
