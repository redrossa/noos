//! How members give each other their hardware, and what a node keeps of it.
//!
//! # The problem
//!
//! `noos resources` on one node lists every member's hardware, but a node can only read its
//! own machine. So each member has to hand its hardware to the others, and a node has to keep
//! what it was handed: a member that is offline is still listed, with what it last gave.
//!
//! # Who gives what to whom
//!
//! A member's hardware comes only from that member, on a connection iroh authenticated as it,
//! and the message carries no node ID: there is nothing in it that could name another node.
//! So a member cannot pass on what a third one gave it, and a stranger cannot pretend to be a
//! member. A node gives its hardware only to a node its record lists as a member, on a
//! connection that claims its own network.
//!
//! # The protocol
//!
//! `noos/resources/1`, apart from the member protocol so that a node on noos 0.1.0, which does
//! not speak it, simply refuses the dial and nothing else changes for it:
//!
//! ```text
//! dialler                                answerer
//! Ask { network }                  ->
//!                                  <-    Hardware { hardware }     the dialler is a member
//! Hardware { hardware }            ->    stores it, then
//!                                  <-    Ack
//! ```
//!
//! The answerer gives first, and only once it has checked the dialler against its record; the
//! dialler gives second, once the answerer has shown it is in the same network. Either side
//! that is not a member, or not in that network, is closed on with a reason instead.
//!
//! # When it happens
//!
//! Nothing tells a node that a member has come back, moved, or restarted on different
//! hardware, so a node keeps trying until it has exchanged hardware with each member: every
//! [`TICK`], it dials each member it has not exchanged with yet in this run, under that
//! member's current join. One exchange covers both directions, so whichever of two members
//! dials first, both are done.
//!
//! - A node that starts has exchanged with nobody, so it dials every member, and they see its
//!   hardware as it is now.
//! - A member that joins again has a new join, so everyone dials it again, and it, having
//!   left, has exchanged with nobody.
//! - A member that is not there is tried again every [`RETRY`], so two members that become
//!   able to reach each other exchange within a few seconds.
//!
//! # What is kept
//!
//! Each member's hardware is kept under the join it was received in, in memory and in
//! [`Config::resources_path`](crate::Config::resources_path), so it survives a restart. It is
//! shown only while that member is still a member by that same join: a member that leaves is
//! forgotten, and one that joins again is unknown until it gives its hardware again. Leaving
//! forgets every member's.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{Connection, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::watch,
    task::JoinSet,
    time::{Instant, timeout},
};

use crate::{
    Error, Hardware, NetworkId, NodeId, Result, frame, fs,
    key_exchange::{self, Dialled},
    membership::{Change, Stamp, Status},
    network_store::NetworkStore,
};

/// The ALPN members give each other their hardware on.
///
/// Its own protocol rather than a message on the member protocol, because a node on noos
/// 0.1.0 cannot read a message it has never heard of, and refusing a dial is something every
/// node already does.
pub(crate) const RESOURCES_ALPN: &[u8] = b"noos/resources/1";

/// How often a node looks for members it has not exchanged hardware with yet.
const TICK: Duration = Duration::from_secs(1);

/// How long a node waits before dialling again a member it could not exchange with.
const RETRY: Duration = Duration::from_secs(2);

/// How long one exchange may take, the dial included.
///
/// A member that is not there costs this, and then [`RETRY`]: well inside the 10 seconds two
/// members have to see each other in once they can.
const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

/// Why a node closed a resources connection: the dialler is not a member of its network.
const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// The reason sent with [`CLOSE_NOT_MEMBER`].
const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// Why a node hung up on an exchange: it is over.
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// The shape of [`Config::resources_path`](crate::Config::resources_path).
const FILE_VERSION: u32 = 1;

/// A message on `noos/resources/1`.
#[derive(Debug, Serialize, Deserialize)]
enum ResourcesMessage {
    /// What the dialler sends first: the network it claims to be a member of.
    Ask { network: [u8; NetworkId::LEN] },
    /// The sender's own hardware, as it read it when it started.
    Hardware { hardware: Hardware },
    /// "I stored it."
    Ack,
}

/// This node's hardware, and what each member last gave it.
#[derive(Debug)]
pub(crate) struct HardwareStore {
    /// `<data_dir>/resources.json`.
    path: PathBuf,
    /// This node's own, read when it started: `None` until that reading is done.
    own: watch::Sender<Option<Hardware>>,
    kept: Mutex<Kept>,
}

#[derive(Debug, Default)]
struct Kept {
    /// What each member gave, under the join it was a member by then.
    received: BTreeMap<NodeId, Received>,
    /// The members this node has exchanged with in this run, each under the join it was a
    /// member by. Not saved: a node that starts again has exchanged with nobody.
    exchanged: HashSet<(NodeId, Change)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Received {
    join: Change,
    hardware: Hardware,
}

/// The file.
#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    members: Vec<StoredMember>,
}

/// One member's hardware as the file holds it.
#[derive(Serialize, Deserialize)]
struct StoredMember {
    id: EndpointId,
    /// The join it was received under.
    join: StoredJoin,
    hardware: Hardware,
}

#[derive(Serialize, Deserialize)]
struct StoredJoin {
    stamp: Stamp,
    by: EndpointId,
}

impl HardwareStore {
    /// What [`path`](crate::Config::resources_path) kept of this node's members' hardware,
    /// with this node's own still to come, from [`set_own`](Self::set_own).
    ///
    /// A file this build cannot read is a node that has kept nothing: unlike the network
    /// record, it says nothing about whom to trust, and every member gives its hardware again
    /// the next time the two meet.
    pub(crate) fn open(path: PathBuf) -> HardwareStore {
        let _ = fs::remove_if_present(&temp_path(&path));
        let received = read_file(&path).unwrap_or_default();

        HardwareStore {
            path,
            own: watch::Sender::new(None),
            kept: Mutex::new(Kept {
                received,
                exchanged: HashSet::new(),
            }),
        }
    }

    /// Keep `hardware` as this node's own, once it has read its machine.
    pub(crate) fn set_own(&self, hardware: Hardware) {
        self.own.send_replace(Some(hardware));
    }

    /// This node's own hardware, waiting for the node to finish reading its machine.
    pub(crate) async fn own(&self) -> Hardware {
        let mut read = self.own.subscribe();
        let own = read
            .wait_for(Option::is_some)
            .await
            .expect("the store holds the sender");
        own.clone().expect("waited until it was read")
    }

    /// Every member in `network`, by node ID, with the hardware it gave by its current join,
    /// if any.
    pub(crate) fn report(&self, network: &NetworkStore) -> Vec<(NodeId, Option<Hardware>)> {
        let kept = self.lock();
        let mut members: Vec<(NodeId, Option<Hardware>)> = network
            .members_with_joins()
            .into_iter()
            .map(|(addr, join)| {
                let node = NodeId::from(addr.id);
                let hardware = kept
                    .received
                    .get(&node)
                    .filter(|received| received.join == join)
                    .map(|received| received.hardware.clone());
                (node, hardware)
            })
            .collect();
        members.sort_by_key(|(node, _)| *node);
        members
    }

    /// Keep `hardware`, which `node` gave while a member by `join`.
    pub(crate) fn receive(&self, node: NodeId, join: Change, hardware: Hardware) {
        let mut kept = self.lock();
        let received = Received { join, hardware };
        if kept.received.get(&node) == Some(&received) {
            return;
        }
        kept.received.insert(node, received);
        self.save(&kept);
    }

    /// Whether this node has exchanged hardware with `node`, a member by `join`, in this run.
    fn exchanged(&self, node: NodeId, join: Change) -> bool {
        self.lock().exchanged.contains(&(node, join))
    }

    fn mark_exchanged(&self, node: NodeId, join: Change) {
        self.lock().exchanged.insert((node, join));
    }

    /// Forget everything kept for a node that is not one of `members` by the join it is kept
    /// under: a member that left, or left and joined again.
    fn prune(&self, members: &HashMap<NodeId, Change>) {
        let mut kept = self.lock();
        let before = kept.received.len();
        kept.received
            .retain(|node, received| members.get(node) == Some(&received.join));
        kept.exchanged
            .retain(|(node, join)| members.get(node) == Some(join));
        if kept.received.len() != before {
            self.save(&kept);
        }
    }

    /// Forget everything `node` gave: what a node does once `node` is removed from its network.
    pub(crate) fn forget(&self, node: NodeId) {
        let mut kept = self.lock();
        kept.exchanged.retain(|(member, _)| *member != node);
        if kept.received.remove(&node).is_some() {
            self.save(&kept);
        }
    }

    /// The members whose hardware is kept, in node ID order.
    #[cfg(test)]
    pub(crate) fn kept(&self) -> Vec<NodeId> {
        self.lock().received.keys().copied().collect()
    }

    /// Forget every member's hardware, and every exchange: what leaving does.
    pub(crate) fn forget_all(&self) {
        let mut kept = self.lock();
        kept.exchanged.clear();
        if kept.received.is_empty() {
            return;
        }
        kept.received.clear();
        self.save(&kept);
    }

    /// Write what is kept, best effort: a node that cannot write it keeps it in memory, and
    /// only a restart loses it.
    fn save(&self, kept: &Kept) {
        let _ = write_file(&self.path, &kept.received);
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("hardware store lock")
    }
}

/// `noos/resources/1`, both ways: it answers members that dial this node, and it is what
/// dials the members this node has not exchanged with.
#[derive(Debug, Clone)]
pub(crate) struct ResourcesHandler {
    network: Arc<NetworkStore>,
    hardware: Arc<HardwareStore>,
    endpoint: Endpoint,
    /// The members `endpoint` has dialled: see [`key_exchange::connect`].
    dialled: Dialled,
}

impl ResourcesHandler {
    pub(crate) fn new(
        network: Arc<NetworkStore>,
        hardware: Arc<HardwareStore>,
        endpoint: Endpoint,
        dialled: Dialled,
    ) -> Self {
        Self {
            network,
            hardware,
            endpoint,
            dialled,
        }
    }

    /// Exchange hardware with every member, for as long as this node runs: see [when it
    /// happens](self#when-it-happens).
    pub(crate) async fn share(self) {
        // Nothing to give before this node has read its machine.
        self.hardware.own().await;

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
            self.hardware.prune(&joins);
            not_before.retain(|node, _| joins.contains_key(node));

            let now = Instant::now();
            for (addr, join) in members {
                let node = NodeId::from(addr.id);
                let waiting = not_before.get(&node).is_some_and(|at| *at > now);
                if waiting || dialling.contains(&node) || self.hardware.exchanged(node, join) {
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

            tokio::time::sleep(TICK).await;
        }
    }

    /// Dial `member`, a member by `join`, and exchange hardware with it. `None` when that
    /// did not finish.
    async fn exchange(&self, member: EndpointAddr, join: Change) -> Option<()> {
        let node = NodeId::from(member.id);
        let network = self.network.network_id()?;

        let connection =
            key_exchange::connect(&self.endpoint, &self.dialled, member, RESOURCES_ALPN)
                .await
                .ok()?;
        let done = self.ask(&connection, node, network, join).await;
        connection.close(CLOSE_DONE, b"done");

        done
    }

    /// The dialler's half of [the protocol](self#the-protocol).
    async fn ask(
        &self,
        connection: &Connection,
        node: NodeId,
        network: NetworkId,
        join: Change,
    ) -> Option<()> {
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        let ask = ResourcesMessage::Ask {
            network: *network.as_bytes(),
        };
        frame::send(&mut send, &ask).await.ok()?;

        let Some(ResourcesMessage::Hardware { hardware }) = frame::recv(&mut recv).await.ok()?
        else {
            return None;
        };

        // Still a member, by the same join, now that it has answered: what it gave is kept
        // under that join, and this node's own goes only to a member.
        if self.network.membership(node) != Some(join) {
            return None;
        }
        self.hardware.receive(node, join, hardware);

        let own = ResourcesMessage::Hardware {
            hardware: self.hardware.own().await,
        };
        frame::send(&mut send, &own).await.ok()?;
        send.finish().ok()?;

        let Some(ResourcesMessage::Ack) = frame::recv(&mut recv).await.ok()? else {
            return None;
        };
        self.hardware.mark_exchanged(node, join);

        Some(())
    }

    /// The answerer's half of [the protocol](self#the-protocol). `Ok(false)` when the
    /// exchange did not finish.
    async fn answer(&self, connection: &Connection) -> Result<bool, AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        let Ok((mut send, mut recv)) = connection.accept_bi().await else {
            return Ok(false);
        };
        let Some(ResourcesMessage::Ask { network }) = frame::recv(&mut recv)
            .await
            .map_err(AcceptError::from_err)?
        else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(false);
        };

        let same_network = self.network.network_id() == Some(NetworkId::from_bytes(network));
        let join = self.network.membership(remote).filter(|_| same_network);
        let Some(join) = join else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(false);
        };

        // Within the exchange's limit: a dialler that asks before this node has read its
        // machine gives up, and tries again later.
        let own = ResourcesMessage::Hardware {
            hardware: self.hardware.own().await,
        };
        frame::send(&mut send, &own)
            .await
            .map_err(AcceptError::from_err)?;

        let Some(ResourcesMessage::Hardware { hardware }) = frame::recv(&mut recv)
            .await
            .map_err(AcceptError::from_err)?
        else {
            return Ok(false);
        };
        if self.network.membership(remote) != Some(join) {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(false);
        }
        self.hardware.receive(remote, join, hardware);
        self.hardware.mark_exchanged(remote, join);

        frame::send(&mut send, &ResourcesMessage::Ack)
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;

        Ok(true)
    }
}

impl ProtocolHandler for ResourcesHandler {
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

/// What the file at `path` keeps, or `None` when there is no file or it cannot be read.
fn read_file(path: &Path) -> Option<BTreeMap<NodeId, Received>> {
    let text = std::fs::read_to_string(path).ok()?;
    let stored: StoredFile = serde_json::from_str(&text).ok()?;
    if stored.version != FILE_VERSION {
        return None;
    }

    Some(
        stored
            .members
            .into_iter()
            .map(|member| {
                let join = Change {
                    stamp: member.join.stamp,
                    by: NodeId::from(member.join.by),
                    status: Status::Joined,
                };
                (
                    NodeId::from(member.id),
                    Received {
                        join,
                        hardware: member.hardware,
                    },
                )
            })
            .collect(),
    )
}

/// Save `received` to `path` the way the network record is saved: a private temp file,
/// synced, renamed over the old one. Nothing kept is no file at all.
fn write_file(path: &Path, received: &BTreeMap<NodeId, Received>) -> Result<()> {
    if received.is_empty() {
        return fs::remove_if_present(path);
    }

    let stored = StoredFile {
        version: FILE_VERSION,
        members: received
            .iter()
            .map(|(node, received)| StoredMember {
                id: (*node).into(),
                join: StoredJoin {
                    stamp: received.join.stamp,
                    by: received.join.by.into(),
                },
                hardware: received.hardware.clone(),
            })
            .collect(),
    };
    let bytes = serde_json::to_vec_pretty(&stored).map_err(|err| {
        Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} could not be encoded: {err}", path.display()),
        ))
    })?;

    let temp = temp_path(path);
    fs::remove_if_present(&temp)?;
    let mut file = fs::create_private_file(&temp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);

    std::fs::rename(&temp, path)?;
    if let Some(dir) = path.parent() {
        fs::sync_dir(dir)?;
    }

    Ok(())
}

/// The file a half-finished write leaves behind.
fn temp_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}

#[cfg(test)]
pub(crate) mod tests {
    use tempfile::TempDir;

    use super::*;

    /// A machine that could say only its operating system.
    pub(crate) fn bare_hardware() -> Hardware {
        Hardware {
            os: "linux".to_owned(),
            arch: None,
            cpu: None,
            memory: None,
            disks: Vec::new(),
            gpus: Vec::new(),
        }
    }

    fn node(seed: u8) -> NodeId {
        NodeId::from(iroh::SecretKey::from_bytes(&[seed; 32]).public())
    }

    fn joined(by: NodeId) -> Change {
        Change {
            stamp: 1,
            by,
            status: Status::Joined,
        }
    }

    /// Forgetting a member drops its hardware from memory and from the file, and keeps every
    /// other member's.
    #[test]
    fn forgetting_a_member_drops_its_hardware_from_the_file() {
        let dir = TempDir::new().expect("a temp dir");
        let path = dir.path().join("resources.json");
        let (this, gone, kept) = (node(1), node(2), node(3));
        let store = HardwareStore::open(path.clone());
        store.receive(gone, joined(this), bare_hardware());
        store.receive(kept, joined(this), bare_hardware());
        assert_eq!(HardwareStore::open(path.clone()).kept().len(), 2);

        store.forget(gone);

        assert_eq!(store.kept(), [kept]);
        assert_eq!(
            HardwareStore::open(path).kept(),
            [kept],
            "the file no longer holds the forgotten member",
        );
    }
}
