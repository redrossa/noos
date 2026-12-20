use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use iroh::{EndpointId, endpoint::Connection, protocol::AcceptError};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};

use crate::{
    Hardware, NetworkId, NodeId, Result,
    exchange::{
        Claim, Exchanged, Exchanger, Gens, Joined, StoredJoin, accept_first, keep_joined, refuse,
    },
    frame, fs,
    membership::Change,
    network_store::NetworkStore,
};

pub(crate) const RESOURCES_ALPN: &[u8] = b"noos/resources/1";

pub(crate) type ResourcesHandler = Exchanger<HardwareStore>;

pub(crate) async fn share(handler: ResourcesHandler) {
    handler.store.own().await;
    handler.share().await;
}

const FILE_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
enum ResourcesMessage {
    Ask { network: [u8; NetworkId::LEN] },
    Hardware { hardware: Hardware },
    Ack,
}

impl Claim for ResourcesMessage {
    fn claimed(&self) -> Option<[u8; NetworkId::LEN]> {
        match self {
            ResourcesMessage::Ask { network, .. } => Some(*network),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct HardwareStore {
    path: PathBuf,
    own: watch::Sender<Option<Hardware>>,
    kept: Mutex<Kept>,
    changed: Notify,
}

#[derive(Debug, Default)]
struct Kept {
    received: BTreeMap<NodeId, Received>,
    exchanged: Gens,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Received {
    join: Change,
    hardware: Hardware,
}

impl Joined for Received {
    fn join(&self) -> Change {
        self.join
    }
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

impl HardwareStore {
    pub(crate) fn open(path: PathBuf) -> HardwareStore {
        let _ = fs::remove_if_present(&fs::temp_path(&path));
        let received = read_file(&path).unwrap_or_default();

        HardwareStore {
            path,
            own: watch::Sender::new(None),
            kept: Mutex::new(Kept {
                received,
                exchanged: Gens::default(),
            }),
            changed: Notify::new(),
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

    pub(crate) fn forget(&self, node: NodeId) {
        let mut kept = self.lock();
        kept.exchanged.forget(node);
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

impl Exchanged for HardwareStore {
    const ALPN: &'static [u8] = RESOURCES_ALPN;

    fn notify(&self) -> &Notify {
        &self.changed
    }

    fn prune(&self, _network: &NetworkStore, members: &HashMap<NodeId, Change>) {
        let mut kept = self.lock();
        kept.exchanged.keep_members(members);
        if keep_joined(&mut kept.received, members) {
            self.save(&kept);
        }
    }

    fn gens<R>(&self, read: impl FnOnce(&mut Gens) -> R) -> R {
        read(&mut self.lock().exchanged)
    }

    async fn give(
        handler: &ResourcesHandler,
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

        if handler.network.membership(node) != Some(join) {
            return None;
        }
        handler.store.receive(node, join, hardware);

        let own = ResourcesMessage::Hardware {
            hardware: handler.store.own().await,
        };
        frame::send(&mut send, &own).await.ok()?;
        send.finish().ok()?;

        let Some(ResourcesMessage::Ack) = frame::recv(&mut recv).await.ok()? else {
            return None;
        };
        handler.store.mark_given(node, join, 0);

        Some(())
    }

    async fn answer(
        handler: &ResourcesHandler,
        connection: &Connection,
    ) -> Result<(), AcceptError> {
        let Some(mut accepted) = accept_first(connection).await else {
            return Ok(());
        };
        let Some((ResourcesMessage::Ask { .. }, join)) =
            accepted.admitted(&handler.network, connection).await?
        else {
            return Ok(());
        };
        let remote = accepted.remote;

        let own = ResourcesMessage::Hardware {
            hardware: handler.store.own().await,
        };
        frame::send(&mut accepted.send, &own)
            .await
            .map_err(AcceptError::from_err)?;

        let Some(ResourcesMessage::Hardware { hardware }) = accepted.message().await? else {
            return Ok(());
        };
        if handler.network.membership(remote) != Some(join) {
            refuse(connection);
            return Ok(());
        }
        handler.store.receive(remote, join, hardware);
        handler.store.mark_given(remote, join, 0);

        frame::send(&mut accepted.send, &ResourcesMessage::Ack)
            .await
            .map_err(AcceptError::from_err)?;
        accepted.send.finish()?;

        Ok(())
    }
}

fn read_file(path: &Path) -> Option<BTreeMap<NodeId, Received>> {
    let stored: StoredFile = fs::read_json(path)?;
    if stored.version != FILE_VERSION {
        return None;
    }

    Some(
        stored
            .members
            .into_iter()
            .map(|member| {
                (
                    NodeId::from(member.id),
                    Received {
                        join: member.join.joined(),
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
                join: StoredJoin::of(received.join),
                hardware: received.hardware.clone(),
            })
            .collect(),
    };
    fs::write_json(path, &stored)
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
        NodeId::seeded(seed)
    }

    fn joined(by: NodeId) -> Change {
        Change::joined_by(by)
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
