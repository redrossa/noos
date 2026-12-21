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
    network_name::now_ms,
    network_store::NetworkStore,
    test_hold::{Exchanges, TestHold, TestIdle},
};

pub(crate) const NAMES_ALPN: &[u8] = b"noos/names/1";

pub(crate) type NamesHandler = Exchanger<NamesStore>;

const FILE_VERSION: u32 = 1;

type NameStamp = (u64, u64);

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
    opened: u64,
    kept: Mutex<Kept>,
    changed: Notify,
    answer_hold: Option<TestHold>,
    message_hold: Option<TestHold>,
    idle: Option<TestIdle>,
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
    stamp: Option<NameStamp>,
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
            opened: now_ms(),
            kept: Mutex::new(Kept {
                own,
                ..Kept::default()
            }),
            changed: Notify::new(),
            answer_hold: None,
            message_hold: None,
            idle: None,
        }
    }

    pub(crate) fn held(
        self,
        answer_hold: Option<TestHold>,
        message_hold: Option<TestHold>,
        idle: Option<TestIdle>,
    ) -> NamesStore {
        NamesStore {
            answer_hold,
            message_hold,
            idle,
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

    fn stamp(&self, generation: u64) -> NameStamp {
        (self.opened, generation)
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

    fn receive(&self, node: NodeId, join: Change, name: Option<&str>, stamp: Option<NameStamp>) {
        let name = name.and_then(|name| name.parse().ok());
        let received = Received { join, name, stamp };

        let mut kept = self.lock();
        let older = kept
            .received
            .get(&node)
            .and_then(|held| held.stamp)
            .zip(stamp)
            .is_some_and(|(held, stamp)| stamp < held);
        if !older {
            kept.received.insert(node, received);
        }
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

    fn report(&self, exchanges: Exchanges) {
        if let Some(idle) = &self.idle {
            idle.report(exchanges);
        }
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
        frame::send_with_tail(&mut send, &message, &names.stamp(generation))
            .await
            .ok()?;
        send.finish().ok()?;

        let Some((NamesMessage::Answer { name }, stamp)) =
            frame::recv_with_tail(&mut recv).await.ok()?
        else {
            return None;
        };

        TestHold::pass(names.answer_hold.as_ref(), || {
            if handler.network.membership(node) != Some(join) {
                return None;
            }
            names.receive(node, join, name.as_deref(), stamp);
            names.mark_given(node, join, generation);

            Some(())
        })
        .await
    }

    async fn answer(handler: &NamesHandler, connection: &Connection) -> Result<(), AcceptError> {
        let Some(mut accepted) = accept_first(connection).await else {
            return Ok(());
        };
        let Some(((NamesMessage::Names { name, .. }, stamp), join)) = accepted
            .admitted_with_tail(&handler.network, connection)
            .await?
        else {
            return Ok(());
        };
        let remote = accepted.remote;
        let (generation, name) = TestHold::pass(handler.store.message_hold.as_ref(), || {
            handler.store.receive(remote, join, name.as_deref(), stamp);
            handler.store.current()
        })
        .await;
        frame::send_with_tail(
            &mut accepted.send,
            &NamesMessage::Answer {
                name: name.map(|name| name.to_string()),
            },
            &handler.store.stamp(generation),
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

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    struct Receiving {
        _dir: TempDir,
        names: NamesStore,
        node: NodeId,
        join: Change,
    }

    impl Receiving {
        fn new() -> Receiving {
            let dir = TempDir::new().expect("a temp dir");
            let names = store(&dir);
            Receiving {
                _dir: dir,
                names,
                node: NodeId::seeded(1),
                join: Change::joined_by(NodeId::seeded(2)),
            }
        }

        fn receive(&self, name: &str, stamp: Option<NameStamp>) -> &Self {
            self.names.receive(self.node, self.join, Some(name), stamp);
            self
        }

        fn holds(&self, expected: &str, what: &str) {
            let held = self
                .names
                .lock()
                .received
                .get(&self.node)
                .and_then(|received| received.name.as_ref().map(ToString::to_string));
            assert_eq!(held.as_deref(), Some(expected), "{what}");
        }
    }

    fn store(dir: &TempDir) -> NamesStore {
        NamesStore::open(dir.path().join("name.json"), None)
    }

    #[test]
    fn a_member_keeps_the_newest_name_a_node_sent() {
        let receiving = Receiving::new();
        receiving
            .receive("new", Some((5, 2)))
            .receive("old", Some((5, 1)))
            .holds("new", "an older stamp is dropped");
        receiving
            .receive("same", Some((5, 2)))
            .holds("same", "of two with the same stamp, the last read");
        receiving
            .receive("restarted", Some((6, 0)))
            .holds("restarted", "a later opening");
    }

    #[test]
    fn a_name_with_no_stamp_is_always_taken() {
        let receiving = Receiving::new();
        receiving
            .receive("stamped", Some((5, 2)))
            .receive("unstamped", None)
            .holds("unstamped", "a name from the previous release");
        receiving
            .receive("stamped-again", Some((5, 1)))
            .holds("stamped-again", "a stamp after none");
    }

    #[test]
    fn a_node_stamps_its_name_with_when_it_opened_and_its_generation() {
        let dir = TempDir::new().expect("a temp dir");
        let names = store(&dir);
        let before = names.stamp(names.current().0);

        names
            .set(Some("next".parse().expect("a valid name")))
            .expect("the name is set");
        let after = names.stamp(names.current().0);

        assert_eq!(before.0, after.0);
        assert!(after > before);
        assert!(store(&dir).stamp(0).0 >= after.0, "a later opening");
    }
}
