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

pub(crate) const RESOURCES_ALPN: &[u8] = b"noos/resources/1";

const TICK: Duration = Duration::from_secs(1);

const RETRY: Duration = Duration::from_secs(2);

const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

const CLOSE_DONE: VarInt = VarInt::from_u32(0);

const FILE_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
enum ResourcesMessage {
    Ask { network: [u8; NetworkId::LEN] },
    Hardware { hardware: Hardware },
    Ack,
}

#[derive(Debug)]
pub(crate) struct HardwareStore {
    path: PathBuf,
    own: watch::Sender<Option<Hardware>>,
    kept: Mutex<Kept>,
}

#[derive(Debug, Default)]
struct Kept {
    received: BTreeMap<NodeId, Received>,
    exchanged: HashSet<(NodeId, Change)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Received {
    join: Change,
    hardware: Hardware,
}

#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    members: Vec<StoredMember>,
}

#[derive(Serialize, Deserialize)]
struct StoredMember {
    id: EndpointId,
    join: StoredJoin,
    hardware: Hardware,
}

#[derive(Serialize, Deserialize)]
struct StoredJoin {
    stamp: Stamp,
    by: EndpointId,
}

impl HardwareStore {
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

    pub(crate) fn set_own(&self, hardware: Hardware) {
        self.own.send_replace(Some(hardware));
    }

    pub(crate) async fn own(&self) -> Hardware {
        let mut read = self.own.subscribe();
        let own = read
            .wait_for(Option::is_some)
            .await
            .expect("the store holds the sender");
        own.clone().expect("waited until it was read")
    }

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

    pub(crate) fn receive(&self, node: NodeId, join: Change, hardware: Hardware) {
        let mut kept = self.lock();
        let received = Received { join, hardware };
        if kept.received.get(&node) == Some(&received) {
            return;
        }
        kept.received.insert(node, received);
        self.save(&kept);
    }

    fn exchanged(&self, node: NodeId, join: Change) -> bool {
        self.lock().exchanged.contains(&(node, join))
    }

    fn mark_exchanged(&self, node: NodeId, join: Change) {
        self.lock().exchanged.insert((node, join));
    }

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

    pub(crate) fn forget(&self, node: NodeId) {
        let mut kept = self.lock();
        kept.exchanged.retain(|(member, _)| *member != node);
        if kept.received.remove(&node).is_some() {
            self.save(&kept);
        }
    }

    #[cfg(test)]
    pub(crate) fn kept(&self) -> Vec<NodeId> {
        self.lock().received.keys().copied().collect()
    }

    pub(crate) fn forget_all(&self) {
        let mut kept = self.lock();
        kept.exchanged.clear();
        if kept.received.is_empty() {
            return;
        }
        kept.received.clear();
        self.save(&kept);
    }

    fn save(&self, kept: &Kept) {
        let _ = write_file(&self.path, &kept.received);
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("hardware store lock")
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ResourcesHandler {
    network: Arc<NetworkStore>,
    hardware: Arc<HardwareStore>,
    endpoint: Endpoint,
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

    pub(crate) async fn share(self) {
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

        let _ = timeout(EXCHANGE_LIMIT, connection.closed()).await;

        Ok(())
    }
}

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

fn temp_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}

#[cfg(test)]
pub(crate) mod tests {
    use tempfile::TempDir;

    use super::*;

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
