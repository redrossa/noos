use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Write,
    path::{Path, PathBuf},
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
    sync::Notify,
    task::JoinSet,
    time::{Instant, timeout},
};

use crate::{
    Error, NamedNode, NetworkId, NodeId, NodeName, Result, frame, fs,
    key_exchange::{self, Dialled},
    membership::Change,
    network_store::NetworkStore,
};

pub(crate) const NAMES_ALPN: &[u8] = b"noos/names/1";

const TICK: Duration = Duration::from_secs(1);

const RETRY: Duration = Duration::from_secs(2);

const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

const CLOSE_DONE: VarInt = VarInt::from_u32(0);

const FILE_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
enum NamesMessage {
    Names {
        network: [u8; NetworkId::LEN],
        name: Option<String>,
    },
    Answer {
        name: Option<String>,
    },
}

#[derive(Debug)]
pub(crate) struct NamesStore {
    path: PathBuf,
    kept: Mutex<Kept>,
    changed: Notify,
}

#[derive(Debug, Default)]
struct Kept {
    own: Option<NodeName>,
    received: BTreeMap<NodeId, Received>,
    given: HashMap<(NodeId, Change), u64>,
    generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Received {
    join: Change,
    name: Option<NodeName>,
}

#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    name: Option<String>,
}

impl NamesStore {
    pub(crate) fn open(path: PathBuf, hostname: Option<&str>) -> NamesStore {
        let _ = fs::remove_if_present(&temp_path(&path));
        let own = read_file(&path).map_or_else(
            || hostname.and_then(NodeName::from_hostname),
            |stored| stored.name.as_deref().and_then(|name| name.parse().ok()),
        );

        NamesStore {
            path,
            kept: Mutex::new(Kept {
                own,
                ..Kept::default()
            }),
            changed: Notify::new(),
        }
    }

    pub(crate) fn set(&self, name: Option<NodeName>) -> Result<()> {
        write_file(&self.path, name.as_ref())?;

        let mut kept = self.lock();
        kept.own = name;
        kept.generation += 1;
        drop(kept);
        self.changed.notify_waiters();

        Ok(())
    }

    pub(crate) fn current(&self) -> (u64, Option<NodeName>) {
        let kept = self.lock();
        (kept.generation, kept.own.clone())
    }

    pub(crate) fn generation(&self) -> u64 {
        self.lock().generation
    }

    pub(crate) fn report(&self, network: &NetworkStore, this: NodeId) -> Vec<NamedNode> {
        let mut named: BTreeMap<NodeId, NodeName> = BTreeMap::new();
        let kept = self.lock();

        if let Some(own) = &kept.own {
            named.insert(this, own.clone());
        }
        for (addr, join) in network.members_with_joins() {
            let node = NodeId::from(addr.id);
            let Some(received) = kept.received.get(&node).filter(|got| got.join == join) else {
                continue;
            };
            if let Some(name) = &received.name {
                named.insert(node, name.clone());
            }
        }

        named
            .into_iter()
            .map(|(node, name)| NamedNode { node, name })
            .collect()
    }

    fn receive(&self, node: NodeId, join: Change, name: Option<&str>) {
        let name = name.and_then(|name| name.parse().ok());
        let received = Received { join, name };

        let mut kept = self.lock();
        kept.received.insert(node, received);
    }

    fn given(&self, node: NodeId, join: Change, generation: u64) -> bool {
        self.lock().given.get(&(node, join)) == Some(&generation)
    }

    fn mark_given(&self, node: NodeId, join: Change, generation: u64) {
        let mut kept = self.lock();
        let given = kept.given.entry((node, join)).or_default();
        *given = (*given).max(generation);
    }

    fn prune(&self, members: &HashMap<NodeId, Change>) {
        let mut kept = self.lock();
        kept.received
            .retain(|node, received| members.get(node) == Some(&received.join));
        kept.given
            .retain(|(node, join), _| members.get(node) == Some(join));
    }

    pub(crate) fn forget_received(&self) {
        self.lock().received.clear();
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("names store lock")
    }
}

#[derive(Debug, Clone)]
pub(crate) struct NamesHandler {
    network: Arc<NetworkStore>,
    names: Arc<NamesStore>,
    endpoint: Endpoint,
    dialled: Dialled,
}

impl NamesHandler {
    pub(crate) fn new(
        network: Arc<NetworkStore>,
        names: Arc<NamesStore>,
        endpoint: Endpoint,
        dialled: Dialled,
    ) -> Self {
        Self {
            network,
            names,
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
            self.names.prune(&joins);
            not_before.retain(|node, _| joins.contains_key(node));

            let now = Instant::now();
            let generation = self.names.generation();
            for (addr, join) in members {
                let node = NodeId::from(addr.id);
                let waiting = not_before.get(&node).is_some_and(|at| *at > now);
                if waiting || dialling.contains(&node) || self.names.given(node, join, generation) {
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
                () = self.names.changed.notified() => (),
            }
        }
    }

    async fn exchange(&self, member: EndpointAddr, join: Change) -> Option<()> {
        let node = NodeId::from(member.id);
        let network = self.network.network_id()?;

        let connection = key_exchange::connect(&self.endpoint, &self.dialled, member, NAMES_ALPN)
            .await
            .ok()?;
        let done = self.give(&connection, node, network, join).await;
        connection.close(CLOSE_DONE, b"done");

        done
    }

    async fn give(
        &self,
        connection: &Connection,
        node: NodeId,
        network: NetworkId,
        join: Change,
    ) -> Option<()> {
        let (generation, name) = self.names.current();
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        let message = NamesMessage::Names {
            network: *network.as_bytes(),
            name: name.map(|name| name.to_string()),
        };
        frame::send(&mut send, &message).await.ok()?;
        send.finish().ok()?;

        let Some(NamesMessage::Answer { name }) = frame::recv(&mut recv).await.ok()? else {
            return None;
        };

        if self.network.membership(node) != Some(join) {
            return None;
        }
        self.names.receive(node, join, name.as_deref());
        self.names.mark_given(node, join, generation);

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
        let Some(NamesMessage::Names { network, name }) = message else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };

        let same_network = self.network.network_id() == Some(NetworkId::from_bytes(network));
        let join = self.network.membership(remote).filter(|_| same_network);
        let Some(join) = join else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };
        self.names.receive(remote, join, name.as_deref());

        let (generation, name) = self.names.current();
        frame::send(
            &mut send,
            &NamesMessage::Answer {
                name: name.map(|name| name.to_string()),
            },
        )
        .await
        .map_err(AcceptError::from_err)?;
        send.finish()?;
        self.names.mark_given(remote, join, generation);

        Ok(())
    }
}

impl ProtocolHandler for NamesHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let answered = timeout(EXCHANGE_LIMIT, self.answer(&connection)).await;
        if let Ok(Err(err)) = answered {
            return Err(err);
        }

        let _ = timeout(EXCHANGE_LIMIT, connection.closed()).await;

        Ok(())
    }
}

pub(crate) fn machine_hostname() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
            return Some(text.trim().to_owned());
        }
    }

    let output = std::process::Command::new("hostname").output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn read_file(path: &Path) -> Option<StoredFile> {
    let text = std::fs::read_to_string(path).ok()?;
    let stored: StoredFile = serde_json::from_str(&text).ok()?;
    (stored.version == FILE_VERSION).then_some(stored)
}

fn write_file(path: &Path, name: Option<&NodeName>) -> Result<()> {
    let stored = StoredFile {
        version: FILE_VERSION,
        name: name.map(std::string::ToString::to_string),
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
