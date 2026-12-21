use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use iroh::{endpoint::Connection, protocol::AcceptError};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::{
    NamedNode, NetworkId, NodeId, NodeName, Result,
    exchange::{
        Claim, Exchanged, Exchanger, Gens, Joined, accept_first, keep_joined, still_joined,
    },
    frame, fs,
    membership::Change,
    network_store::NetworkStore,
    test_hold::TestHold,
};

pub(crate) const NAMES_ALPN: &[u8] = b"noos/names/1";

pub(crate) type NamesHandler = Exchanger<NamesStore>;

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

impl Claim for NamesMessage {
    fn claimed(&self) -> Option<[u8; NetworkId::LEN]> {
        match self {
            NamesMessage::Names { network, .. } => Some(*network),
            NamesMessage::Answer { .. } => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct NamesStore {
    path: PathBuf,
    kept: Mutex<Kept>,
    changed: Notify,
    answer_hold: Option<TestHold>,
    message_hold: Option<TestHold>,
}

#[derive(Debug, Default)]
struct Kept {
    own: Option<NodeName>,
    received: BTreeMap<NodeId, Received>,
    gens: Gens,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Received {
    join: Change,
    name: Option<NodeName>,
}

impl Joined for Received {
    fn join(&self) -> Change {
        self.join
    }
}

#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    name: Option<String>,
}

impl NamesStore {
    pub(crate) fn open(path: PathBuf, hostname: Option<&str>) -> NamesStore {
        let _ = fs::remove_if_present(&fs::temp_path(&path));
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
            answer_hold: None,
            message_hold: None,
        }
    }

    pub(crate) fn held(
        self,
        answer_hold: Option<TestHold>,
        message_hold: Option<TestHold>,
    ) -> NamesStore {
        NamesStore {
            answer_hold,
            message_hold,
            ..self
        }
    }

    pub(crate) fn set(&self, name: Option<NodeName>) -> Result<()> {
        write_file(&self.path, name.as_ref())?;

        let mut kept = self.lock();
        kept.own = name;
        kept.gens.bump();
        drop(kept);
        self.changed.notify_waiters();

        Ok(())
    }

    pub(crate) fn current(&self) -> (u64, Option<NodeName>) {
        let kept = self.lock();
        (kept.gens.generation(), kept.own.clone())
    }

    pub(crate) fn report(&self, network: &NetworkStore, this: NodeId) -> Vec<NamedNode> {
        let mut named: BTreeMap<NodeId, NodeName> = BTreeMap::new();
        let kept = self.lock();

        if let Some(own) = &kept.own {
            named.insert(this, own.clone());
        }
        for (node, received) in still_joined(&kept.received, network) {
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

    pub(crate) fn forget_received(&self) {
        self.lock().received.clear();
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("names store lock")
    }
}

impl Exchanged for NamesStore {
    const ALPN: &'static [u8] = NAMES_ALPN;

    fn notify(&self) -> &Notify {
        &self.changed
    }

    fn prune(&self, _network: &NetworkStore, members: &HashMap<NodeId, Change>) {
        keep_joined(&mut self.lock().received, members);
    }

    fn gens<R>(&self, read: impl FnOnce(&mut Gens) -> R) -> R {
        read(&mut self.lock().gens)
    }

    async fn give(
        handler: &NamesHandler,
        connection: &Connection,
        node: NodeId,
        network: NetworkId,
        join: Change,
    ) -> Option<()> {
        let names = &handler.store;
        let (generation, name) = names.current();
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

        TestHold::pass(names.answer_hold.as_ref(), || {
            if handler.network.membership(node) != Some(join) {
                return None;
            }
            names.receive(node, join, name.as_deref());
            names.mark_given(node, join, generation);

            Some(())
        })
        .await
    }

    async fn answer(handler: &NamesHandler, connection: &Connection) -> Result<(), AcceptError> {
        let Some(mut accepted) = accept_first(connection).await else {
            return Ok(());
        };
        let Some((NamesMessage::Names { name, .. }, join)) =
            accepted.admitted(&handler.network, connection).await?
        else {
            return Ok(());
        };
        let remote = accepted.remote;
        let (generation, name) = TestHold::pass(handler.store.message_hold.as_ref(), || {
            handler.store.receive(remote, join, name.as_deref());
            handler.store.current()
        })
        .await;
        frame::send(
            &mut accepted.send,
            &NamesMessage::Answer {
                name: name.map(|name| name.to_string()),
            },
        )
        .await
        .map_err(AcceptError::from_err)?;
        accepted.send.finish()?;
        handler.store.mark_given(remote, join, generation);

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
    let stored: StoredFile = fs::read_json(path)?;
    (stored.version == FILE_VERSION).then_some(stored)
}

fn write_file(path: &Path, name: Option<&NodeName>) -> Result<()> {
    let stored = StoredFile {
        version: FILE_VERSION,
        name: name.map(std::string::ToString::to_string),
    };
    fs::write_json(path, &stored)
}
