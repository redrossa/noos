use std::{
    collections::BTreeSet,
    fmt,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock},
};

use iroh::{EndpointAddr, EndpointId, TransportAddr};
use serde::{Deserialize, Serialize};

use crate::network_name::{self, NameChange, NetworkName};
use crate::{
    Error, Member, Network, NetworkId, NodeId, Result, fs,
    membership::{self, Addr, Change, Entry, Stamp, Status},
};

const RECORD_VERSION: u32 = 2;

#[derive(Debug)]
pub(crate) struct NetworkStore {
    path: PathBuf,
    this_node: NodeId,
    state: Mutex<NetworkState>,
    advertised: Mutex<Option<EndpointAddr>>,
    joining: Mutex<bool>,
    members_changed: OnceLock<MembersChanged>,
}

type HearMembers = dyn Fn(&BTreeSet<NodeId>) + Send + Sync;

struct MembersChanged(Box<HearMembers>);

impl fmt::Debug for MembersChanged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MembersChanged")
    }
}

pub(crate) struct JoinInFlight<'a> {
    store: &'a NetworkStore,
    pub(crate) counter: Stamp,
}

impl Drop for JoinInFlight<'_> {
    fn drop(&mut self) {
        let _state = self.store.lock();
        *self.store.joining() = false;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NetworkState {
    counter: Stamp,
    network: Option<NetworkId>,
    entries: Vec<Entry>,
    removed: BTreeSet<NodeId>,
    name: Option<NameChange>,
}

impl NetworkState {
    fn empty() -> Self {
        Self {
            counter: 0,
            network: None,
            entries: Vec::new(),
            removed: BTreeSet::new(),
            name: None,
        }
    }

    fn tick(&mut self) -> Stamp {
        self.counter = self.counter.saturating_add(1);
        self.counter
    }

    fn absorb(&mut self, theirs: &[Entry]) {
        self.entries = membership::merge(&self.entries, theirs);
        let newest = theirs.iter().map(Entry::newest_stamp).max().unwrap_or(0);
        self.counter = self.counter.max(newest);
    }

    fn learn(&mut self, this_node: NodeId, counter: Stamp, theirs: &[Entry]) {
        self.counter = self.counter.max(counter);
        let newest = theirs.iter().map(Entry::newest_stamp).max().unwrap_or(0);
        self.counter = self.counter.max(newest);

        let others: Vec<Entry> = theirs
            .iter()
            .filter(|entry| entry.node != this_node)
            .cloned()
            .collect();
        self.absorb(&others);
    }

    fn members(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .filter(|entry| entry.is_member() && !self.removed.contains(&entry.node))
    }

    fn member(&self, node: NodeId) -> Option<&Entry> {
        self.members().find(|entry| entry.node == node)
    }

    fn member_ids(&self) -> BTreeSet<NodeId> {
        if self.network.is_none() {
            return BTreeSet::new();
        }
        self.members().map(|entry| entry.node).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Greeting {
    Welcome { network: NetworkId, counter: Stamp },
    NotInNetwork { counter: Stamp },
    NotMember,
    Joining,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removal {
    Removed,
    NotInNetwork,
    Itself,
    NotMember,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Admitted {
    pub(crate) network: NetworkId,
    pub(crate) joined: Entry,
    pub(crate) counter: Stamp,
    pub(crate) entries: Vec<Entry>,
    pub(crate) others: Vec<EndpointAddr>,
}

#[derive(Serialize, Deserialize)]
struct StoredRecord {
    version: u32,
    counter: Stamp,
    network: Option<String>,
    nodes: Vec<StoredEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<EndpointId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network_name: Option<StoredName>,
}

#[derive(Serialize, Deserialize)]
struct StoredName {
    name: Option<String>,
    stamp: u64,
    by: EndpointId,
}

#[derive(Serialize, Deserialize)]
struct StoredEntry {
    id: EndpointId,
    addr: StoredAddr,
    change: StoredChange,
}

#[derive(Serialize, Deserialize)]
struct StoredAddr {
    stamp: Stamp,
    addrs: BTreeSet<TransportAddr>,
}

#[derive(Serialize, Deserialize)]
struct StoredChange {
    status: StoredStatus,
    stamp: Stamp,
    by: EndpointId,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StoredStatus {
    Joined,
    Left,
}

impl NetworkStore {
    pub(crate) fn open(path: PathBuf, this_node: NodeId) -> Result<NetworkStore> {
        fs::remove_if_present(&temp_path(&path))?;

        let state = read_record(&path)?.unwrap_or_else(NetworkState::empty);

        Ok(NetworkStore {
            path,
            this_node,
            state: Mutex::new(state),
            advertised: Mutex::new(None),
            joining: Mutex::new(false),
            members_changed: OnceLock::new(),
        })
    }

    pub(crate) fn on_members_changed(
        &self,
        hear: impl Fn(&BTreeSet<NodeId>) + Send + Sync + 'static,
    ) {
        let _ = self.members_changed.set(MembersChanged(Box::new(hear)));
    }

    pub(crate) fn member_ids(&self) -> BTreeSet<NodeId> {
        self.lock().member_ids()
    }

    pub(crate) fn with_members<T>(&self, act: impl FnOnce(&BTreeSet<NodeId>) -> T) -> T {
        let state = self.lock();
        act(&state.member_ids())
    }

    pub(crate) fn network(&self) -> Network {
        let state = self.lock();

        Network {
            network: state.network,
            members: state
                .members()
                .map(|entry| Member {
                    node: entry.node,
                    connection: None,
                })
                .collect(),
        }
    }

    #[cfg(test)]
    pub(crate) fn is_member(&self, node: NodeId) -> bool {
        self.lock().member(node).is_some()
    }

    pub(crate) fn member_addr(&self, node: NodeId) -> Option<EndpointAddr> {
        self.lock()
            .member(node)
            .map(|entry| entry.addr.addr.clone())
    }

    pub(crate) fn network_id(&self) -> Option<NetworkId> {
        self.lock().network
    }

    #[cfg(test)]
    pub(crate) fn counter(&self) -> Stamp {
        self.lock().counter
    }

    pub(crate) fn merge(&self, entries: &[Entry]) -> Result<()> {
        let this_node = self.this_node;

        self.update(|state| {
            state.learn(this_node, 0, entries);
            Ok(())
        })
    }

    pub(crate) fn accept_join(
        &self,
        joiner: EndpointAddr,
        joiner_counter: Stamp,
    ) -> Result<Admitted> {
        let node = NodeId::from(joiner.id);
        let by = self.this_node;

        self.update(|state| {
            if state.removed.contains(&node) {
                return Err(Error::Removed { node: by });
            }

            let network = state.network.unwrap_or_else(NetworkId::generate);
            state.network = Some(network);

            state.counter = state.counter.max(joiner_counter);
            let stamp = state.tick();
            let entry = Entry::joined(joiner, stamp, by);
            state.absorb(std::slice::from_ref(&entry));

            let others = state
                .members()
                .filter(|entry| entry.node != node)
                .map(|entry| entry.addr.addr.clone())
                .collect();

            Ok(Admitted {
                network,
                joined: entry,
                counter: state.counter,
                entries: state.entries.clone(),
                others,
            })
        })
    }

    pub(crate) fn record_join(
        &self,
        network: NetworkId,
        counter: Stamp,
        entries: &[Entry],
    ) -> Result<()> {
        let this_node = self.this_node;

        self.update(|state| {
            match state.network {
                Some(existing) if existing != network => {
                    return Err(Error::AlreadyInNetwork { network: existing });
                }
                _ => state.network = Some(network),
            }

            state.learn(this_node, counter, entries);

            Ok(())
        })
    }

    pub(crate) fn greet(
        &self,
        claimed: NetworkId,
        dialler: NodeId,
        dialler_counter: Stamp,
    ) -> Result<Greeting> {
        {
            let state = self.lock();
            if state.network == Some(claimed) {
                return Ok(if state.member(dialler).is_some() {
                    Greeting::Welcome {
                        network: claimed,
                        counter: state.counter,
                    }
                } else {
                    Greeting::NotMember
                });
            }
        }

        self.update(|state| {
            if state.network == Some(claimed) {
                return Ok(Greeting::NotMember);
            }
            if *self.joining() {
                return Ok(Greeting::Joining);
            }
            state.counter = state.counter.max(dialler_counter);
            Ok(Greeting::NotInNetwork {
                counter: state.tick(),
            })
        })
    }

    pub(crate) fn sync_state(&self) -> Option<(NetworkId, Stamp, Vec<Entry>)> {
        let state = self.lock();
        let network = state.network?;

        Some((network, state.counter, state.entries.clone()))
    }

    pub(crate) fn sync(
        &self,
        network: NetworkId,
        sender: NodeId,
        counter: Stamp,
        entries: &[Entry],
        sender_addr: &EndpointAddr,
    ) -> Result<Option<(Stamp, Vec<Entry>)>> {
        let this_node = self.this_node;

        if self.network_id() != Some(network) {
            return Ok(None);
        }

        self.update(|state| {
            if state.network != Some(network) {
                return Ok(None);
            }
            state.learn(this_node, counter, entries);

            let own = NodeId::from(sender_addr.id) == sender && !sender_addr.addrs.is_empty();
            if own && let Some(entry) = state.entries.iter_mut().find(|e| e.node == sender) {
                let told = Addr {
                    stamp: counter,
                    addr: sender_addr.clone(),
                };
                entry.addr = entry.addr.clone().max(told);
            }

            Ok(Some((state.counter, state.entries.clone())))
        })
    }

    pub(crate) fn advertise(&self, current: &EndpointAddr) -> Result<()> {
        let mut advertised = self.advertised.lock().expect("advertised address lock");
        if advertised.as_ref() == Some(current) {
            return Ok(());
        }

        self.update(|state| {
            state.tick();
            Ok(())
        })?;
        *advertised = Some(current.clone());

        Ok(())
    }

    pub(crate) fn start_join(&self) -> JoinInFlight<'_> {
        let state = self.lock();
        *self.joining() = true;

        JoinInFlight {
            store: self,
            counter: state.counter,
        }
    }

    pub(crate) fn members_to_sync(&self) -> Vec<EndpointAddr> {
        let state = self.lock();
        if state.network.is_none() {
            return Vec::new();
        }

        state
            .members()
            .map(|entry| entry.addr.addr.clone())
            .collect()
    }

    pub(crate) fn members_with_joins(&self) -> Vec<(EndpointAddr, Change)> {
        let state = self.lock();
        if state.network.is_none() {
            return Vec::new();
        }

        state
            .members()
            .map(|entry| (entry.addr.addr.clone(), entry.change))
            .collect()
    }

    pub(crate) fn membership(&self, node: NodeId) -> Option<Change> {
        let state = self.lock();
        state.network?;

        state.member(node).map(|entry| entry.change)
    }

    pub(crate) fn record_left(&self, node: NodeId, stamp: Stamp) -> Result<()> {
        self.update(|state| {
            let addr = state
                .entries
                .iter()
                .find(|entry| entry.node == node)
                .map_or_else(
                    || Addr {
                        stamp: 0,
                        addr: EndpointAddr::new(node.into()),
                    },
                    |entry| entry.addr.clone(),
                );
            let left = Entry {
                node,
                addr,
                change: Change {
                    stamp,
                    by: node,
                    status: Status::Left,
                },
            };
            state.absorb(&[left]);
            Ok(())
        })
    }

    pub(crate) fn stamp_leave(&self) -> Result<Option<(Change, Vec<EndpointAddr>)>> {
        let this_node = self.this_node;

        if self.network_id().is_none() {
            return Ok(None);
        }

        self.update(|state| {
            if state.network.is_none() {
                return Ok(None);
            }
            let left = Change {
                stamp: state.tick(),
                by: this_node,
                status: Status::Left,
            };
            let members = state
                .members()
                .map(|entry| entry.addr.addr.clone())
                .collect();
            Ok(Some((left, members)))
        })
    }

    pub(crate) fn is_removed(&self, node: NodeId) -> bool {
        self.lock().removed.contains(&node)
    }

    pub(crate) fn remove(&self, node: NodeId) -> Result<Removal> {
        let this_node = self.this_node;

        self.update(|state| {
            if state.network.is_none() {
                return Ok(Removal::NotInNetwork);
            }
            if node == this_node {
                return Ok(Removal::Itself);
            }
            if state.member(node).is_none() {
                return Ok(Removal::NotMember);
            }

            state.removed.insert(node);
            Ok(Removal::Removed)
        })
    }

    pub(crate) fn removals(&self) -> Option<(NetworkId, Vec<NodeId>)> {
        let state = self.lock();
        let network = state.network?;

        Some((network, state.removed.iter().copied().collect()))
    }

    pub(crate) fn learn_removals(
        &self,
        network: NetworkId,
        from: NodeId,
        removed: &[NodeId],
    ) -> Result<Option<Vec<NodeId>>> {
        let this_node = self.this_node;

        self.update(|state| {
            if state.network != Some(network) || state.member(from).is_none() {
                return Ok(None);
            }

            let mut learned = Vec::new();
            for node in removed {
                if *node != this_node && state.removed.insert(*node) {
                    learned.push(*node);
                }
            }
            Ok(Some(learned))
        })
    }

    pub(crate) fn forget_network(&self) -> Result<()> {
        self.update(|state| {
            state.network = None;
            state.entries.clear();
            state.removed.clear();
            state.name = None;
            Ok(())
        })
    }

    pub(crate) fn network_name(&self) -> Option<(NetworkId, Option<NameChange>)> {
        let state = self.lock();
        state.network.map(|network| (network, state.name.clone()))
    }

    pub(crate) fn set_network_name(&self, name: Option<NetworkName>, now_ms: u64) -> Result<()> {
        let by = self.this_node;
        self.update(|state| {
            if state.network.is_none() {
                return Err(Error::NotInNetwork);
            }
            let stamp = network_name::next_stamp(now_ms, state.name.as_ref());
            state.name = Some(NameChange { name, stamp, by });
            Ok(())
        })
    }

    pub(crate) fn take_network_name(
        &self,
        network: NetworkId,
        from: NodeId,
        join: Change,
        change: NameChange,
    ) -> Result<bool> {
        self.update(|state| {
            let member = state.member(from).map(|entry| entry.change);
            let newer = state.name.as_ref().is_none_or(|held| change.beats(held));
            if state.network != Some(network) || member != Some(join) || !newer {
                return Ok(false);
            }
            state.name = Some(change);
            Ok(true)
        })
    }

    pub(crate) fn update<T>(
        &self,
        change: impl FnOnce(&mut NetworkState) -> Result<T>,
    ) -> Result<T> {
        let mut state = self.lock();

        let mut candidate = state.clone();

        let done = change(&mut candidate)?;

        candidate.entries.sort_by_key(|entry| entry.node);
        if candidate != *state {
            write_record(&self.path, &candidate)?;
            *state = candidate;

            if let Some(hear) = self.members_changed.get() {
                (hear.0)(&state.member_ids());
            }
        }

        Ok(done)
    }

    fn lock(&self) -> MutexGuard<'_, NetworkState> {
        self.state.lock().expect("network record lock")
    }

    fn joining(&self) -> MutexGuard<'_, bool> {
        self.joining.lock().expect("join flag lock")
    }
}

fn write_record(path: &Path, state: &NetworkState) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(&to_stored(state)).map_err(|err| {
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

fn read_record(path: &Path) -> Result<Option<NetworkState>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(Error::Io(err)),
    };

    let value: serde_json::Value = serde_json::from_str(&text).map_err(|err| {
        unreadable_record(format!("{} is not a network record: {err}", path.display()))
    })?;

    let given = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            unreadable_record(format!(
                "{} is a network record with no version, so this build cannot tell what \
                 shape it is",
                path.display(),
            ))
        })?;

    if given != u64::from(RECORD_VERSION) {
        return Err(unreadable_record(format!(
            "{} says version {}, which this version of noos cannot read (it writes \
             version {}): remove the file to start over with no network",
            path.display(),
            given,
            RECORD_VERSION,
        )));
    }

    let stored: StoredRecord = serde_json::from_value(value).map_err(|err| {
        unreadable_record(format!(
            "{} is a version {} network record with something wrong in it: {err}",
            path.display(),
            RECORD_VERSION,
        ))
    })?;

    Ok(Some(from_stored(stored)?))
}

fn from_stored(stored: StoredRecord) -> Result<NetworkState> {
    let network = match stored.network {
        Some(text) => Some(text.parse::<NetworkId>()?),
        None => None,
    };

    let entries: Vec<Entry> = stored
        .nodes
        .into_iter()
        .map(|stored| Entry {
            node: NodeId::from(stored.id),
            addr: Addr {
                stamp: stored.addr.stamp,
                addr: EndpointAddr::from_parts(stored.id, stored.addr.addrs),
            },
            change: Change {
                stamp: stored.change.stamp,
                by: NodeId::from(stored.change.by),
                status: match stored.change.status {
                    StoredStatus::Joined => Status::Joined,
                    StoredStatus::Left => Status::Left,
                },
            },
        })
        .collect();

    let name = stored
        .network_name
        .filter(|_| network.is_some())
        .and_then(|stored| {
            let name = match stored.name {
                Some(text) => Some(text.parse::<NetworkName>().ok()?),
                None => None,
            };
            Some(NameChange {
                name,
                stamp: stored.stamp,
                by: NodeId::from(stored.by),
            })
        });

    let mut state = NetworkState {
        counter: stored.counter,
        network,
        entries: Vec::new(),
        removed: stored.removed.into_iter().map(NodeId::from).collect(),
        name,
    };
    state.absorb(&entries);

    Ok(state)
}

fn to_stored(state: &NetworkState) -> StoredRecord {
    StoredRecord {
        version: RECORD_VERSION,
        counter: state.counter,
        network: state.network.map(|id| id.to_string()),
        nodes: state
            .entries
            .iter()
            .map(|entry| StoredEntry {
                id: entry.node.into(),
                addr: StoredAddr {
                    stamp: entry.addr.stamp,
                    addrs: entry.addr.addr.addrs.clone(),
                },
                change: StoredChange {
                    status: match entry.change.status {
                        Status::Joined => StoredStatus::Joined,
                        Status::Left => StoredStatus::Left,
                    },
                    stamp: entry.change.stamp,
                    by: entry.change.by.into(),
                },
            })
            .collect(),
        removed: state.removed.iter().map(|node| (*node).into()).collect(),
        network_name: state.name.as_ref().map(|change| StoredName {
            name: change.name.as_ref().map(NetworkName::to_string),
            stamp: change.stamp,
            by: change.by.into(),
        }),
    }
}

fn unreadable_record(message: String) -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        message,
    ))
}

fn temp_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}

#[cfg(test)]
mod tests {
    use std::{
        fs::File,
        io::Read,
        net::{Ipv4Addr, SocketAddr},
    };

    use iroh::{EndpointAddr, SecretKey, TransportAddr};
    use tempfile::TempDir;

    use super::*;

    fn node(seed: u8) -> NodeId {
        NodeId::from(SecretKey::from_bytes(&[seed; 32]).public())
    }

    fn me() -> NodeId {
        node(200)
    }

    fn addr(node: NodeId, port: u16) -> EndpointAddr {
        EndpointAddr::from_parts(
            node.into(),
            [TransportAddr::Ip(SocketAddr::from((
                Ipv4Addr::LOCALHOST,
                port,
            )))],
        )
    }

    fn entry(node: NodeId, port: u16, status: Status, stamp: Stamp) -> Entry {
        Entry {
            node,
            addr: Addr {
                stamp,
                addr: addr(node, port),
            },
            change: Change {
                stamp,
                by: me(),
                status,
            },
        }
    }

    fn joined(node: NodeId, port: u16, stamp: Stamp) -> Entry {
        entry(node, port, Status::Joined, stamp)
    }

    fn network_id(seed: u8) -> NetworkId {
        NetworkId::from_bytes([seed; NetworkId::LEN])
    }

    struct Dir(TempDir);

    impl Dir {
        fn new() -> Dir {
            Dir(TempDir::new().expect("temp dir"))
        }

        fn path(&self) -> PathBuf {
            self.0.path().join("network.json")
        }

        fn open(&self) -> NetworkStore {
            NetworkStore::open(self.path(), me()).expect("open the record")
        }

        fn text(&self) -> String {
            let mut text = String::new();
            File::open(self.path())
                .expect("the record should exist")
                .read_to_string(&mut text)
                .expect("the record should read");
            text
        }
    }

    fn fill(store: &NetworkStore) {
        store
            .update(|state| {
                state.network = Some(network_id(7));
                state.absorb(&[joined(node(1), 44300, 1), joined(node(2), 44301, 2)]);
                Ok(())
            })
            .expect("save a network record");
    }

    fn held_name(store: &NetworkStore) -> Option<String> {
        store
            .network_name()
            .and_then(|(_, change)| change)
            .and_then(|change| change.name)
            .map(|name| name.to_string())
    }

    fn named(text: &str) -> NetworkName {
        text.parse().expect("a valid name")
    }

    fn name_change(text: &str, stamp: u64, by: NodeId) -> NameChange {
        NameChange {
            name: Some(named(text)),
            stamp,
            by,
        }
    }

    fn join_of(store: &NetworkStore, member: NodeId) -> Change {
        store.membership(member).expect("a member")
    }

    #[test]
    fn the_network_name_is_kept_in_the_record() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store
            .set_network_name(Some(named("reno")), 1000)
            .expect("name the network");
        assert!(dir.text().contains("\"network_name\""), "{}", dir.text());
        assert_eq!(held_name(&dir.open()).as_deref(), Some("reno"));

        store.set_network_name(None, 2000).expect("clear it");
        let again = dir.open();
        assert_eq!(held_name(&again), None);
        assert!(
            again.network_name().expect("in a network").1.is_some(),
            "the clear is a change the record keeps"
        );
    }

    #[test]
    fn a_record_without_a_name_has_none_and_no_network_has_no_name() {
        let dir = Dir::new();
        let store = dir.open();
        assert!(store.network_name().is_none());
        assert!(matches!(
            store.set_network_name(Some(named("reno")), 1000),
            Err(Error::NotInNetwork)
        ));
        fill(&store);
        assert_eq!(store.network_name(), Some((network_id(7), None)));
        assert!(!dir.text().contains("network_name"), "{}", dir.text());
    }

    #[test]
    fn a_change_made_after_learning_one_from_a_fast_clock_still_wins() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        let member = node(1);
        let fast = name_change("fast", 9000, member);
        assert!(
            store
                .take_network_name(network_id(7), member, join_of(&store, member), fast)
                .expect("take it")
        );

        store
            .set_network_name(Some(named("mine")), 5000)
            .expect("rename it");
        let (_, held) = store.network_name().expect("in a network");
        let held = held.expect("a change");
        assert_eq!(held.name, Some(named("mine")));
        assert_eq!(held.stamp, 9001);
    }

    #[test]
    fn a_change_is_taken_only_from_a_member_for_this_network_when_newer() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        let member = node(1);
        let join = join_of(&store, member);
        let take = |network, from, join, change| {
            store
                .take_network_name(network, from, join, change)
                .expect("the record saves")
        };

        assert!(take(
            network_id(7),
            member,
            join,
            name_change("reno", 2000, member)
        ));
        assert!(!take(
            network_id(7),
            member,
            join,
            name_change("older", 1000, member)
        ));
        assert!(!take(
            network_id(8),
            member,
            join,
            name_change("other", 3000, member)
        ));
        assert!(!take(
            network_id(7),
            node(9),
            join,
            name_change("stranger", 3000, node(9))
        ));
        let stale = Change {
            stamp: join.stamp + 1,
            ..join
        };
        assert!(!take(
            network_id(7),
            member,
            stale,
            name_change("rejoined", 3000, member)
        ));
        assert_eq!(held_name(&store).as_deref(), Some("reno"));
    }

    #[test]
    fn forgetting_the_network_forgets_its_name() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store
            .set_network_name(Some(named("reno")), 1000)
            .expect("name the network");
        store.forget_network().expect("leave");
        assert!(store.network_name().is_none());
        assert!(!dir.text().contains("network_name"), "{}", dir.text());

        store
            .record_join(network_id(8), 0, &[])
            .expect("join another network");
        assert_eq!(store.network_name(), Some((network_id(8), None)));
    }

    #[test]
    fn a_saved_network_loads_back() {
        let dir = Dir::new();
        let first = dir.open();
        fill(&first);

        let again = dir.open();
        let loaded = again.network();
        let stored = first.network();

        assert_eq!(
            loaded, stored,
            "a restart must read back what the last run stored"
        );
        assert_eq!(
            loaded.network,
            Some(network_id(7)),
            "the network ID must survive",
        );
        assert_eq!(loaded.members.len(), 2, "{loaded:?}");
    }

    #[test]
    fn a_saved_record_keeps_every_entry_and_the_counter() {
        let dir = Dir::new();
        let first = dir.open();
        fill(&first);
        first
            .update(|state| {
                state.absorb(&[entry(node(3), 44302, Status::Left, 3)]);
                Ok(())
            })
            .expect("save a removal marker");

        let again = dir.open();

        assert_eq!(
            *again.lock(),
            *first.lock(),
            "stamps, recorders, addresses, removal markers and the counter all survive",
        );
    }

    #[test]
    fn a_missing_record_means_no_network() {
        let dir = Dir::new();
        let store = dir.open();

        let network = store.network();
        assert_eq!(
            network,
            Network::default(),
            "no file means no network, not an empty network",
        );
        assert_eq!(
            store.lock().counter,
            0,
            "and a counter that has not started"
        );
        assert!(
            !dir.path().exists(),
            "a node in no network writes no record: {}",
            dir.path().display(),
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_record_is_private_to_its_owner() {
        use std::os::unix::fs::PermissionsExt;

        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let mode = std::fs::metadata(dir.path())
            .expect("the record should exist")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o600,
            "the record says who this node trusts, so only its owner may read it",
        );
    }

    #[test]
    fn the_record_is_json_that_names_its_version() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let text = dir.text();
        let value: serde_json::Value = serde_json::from_str(&text).expect("a JSON record");

        assert_eq!(
            value["version"].as_u64(),
            Some(2),
            "the file has to say which shape it is, so a later one is not misread: {text}",
        );
        assert_eq!(value["counter"].as_u64(), Some(2), "{text}");
        assert_eq!(
            value["network"].as_str(),
            Some(network_id(7).to_string().as_str()),
            "the network ID is the readable hex `noos net` prints: {text}",
        );

        let nodes = value["nodes"].as_array().expect("a node list");
        assert_eq!(nodes.len(), 2, "{text}");

        let first = nodes
            .iter()
            .find(|entry| entry["id"].as_str() == Some(node(1).to_string().as_str()))
            .unwrap_or_else(|| panic!("each entry is named by its node ID: {text}"));
        assert!(
            first["addr"]["addrs"]
                .to_string()
                .contains(&SocketAddr::from((Ipv4Addr::LOCALHOST, 44300)).to_string()),
            "and by where it was last reachable: {text}",
        );
        assert_eq!(first["addr"]["stamp"].as_u64(), Some(1), "{text}");
        assert_eq!(first["change"]["status"].as_str(), Some("joined"), "{text}");
        assert_eq!(first["change"]["stamp"].as_u64(), Some(1), "{text}");
        assert_eq!(
            first["change"]["by"].as_str(),
            Some(me().to_string().as_str()),
            "{text}",
        );
    }

    #[test]
    fn a_record_of_another_version_is_refused() {
        let dir = Dir::new();
        std::fs::write(
            dir.path(),
            r#"{"version":3,"counter":0,"network":null,"nodes":[]}"#,
        )
        .expect("write a record of a newer shape");

        let err = NetworkStore::open(dir.path(), me()).expect_err("this build cannot read v3");

        assert!(
            matches!(err, Error::Io(_)),
            "expected a report about the record, got {err:?}"
        );
        assert!(
            format!("{err}").contains("version"),
            "and it should name the version it could not read: {err}",
        );
    }

    #[test]
    fn a_version_1_record_is_refused() {
        let dir = Dir::new();
        let member = node(1);
        std::fs::write(
            dir.path(),
            format!(
                r#"{{"version":1,"network":"{}","members":[{{"id":"{member}","addrs":[]}}]}}"#,
                network_id(7),
            ),
        )
        .expect("write a version 1 record");

        let err = NetworkStore::open(dir.path(), me()).expect_err("version 1 is not read");

        assert!(matches!(err, Error::Io(_)), "{err:?}");
        assert!(
            format!("{err}").contains("version 1, which this version of noos cannot read"),
            "the same report as any other version this build cannot read: {err}",
        );
    }

    #[test]
    fn a_record_with_no_version_is_refused() {
        let dir = Dir::new();
        std::fs::write(dir.path(), r#"{"network":null,"nodes":[]}"#)
            .expect("write a record that does not say what shape it is");

        let err = NetworkStore::open(dir.path(), me()).expect_err("no version means no shape");

        assert!(matches!(err, Error::Io(_)), "{err:?}");
        assert!(
            format!("{err}").contains("version"),
            "and it says what is missing: {err}",
        );
    }

    #[test]
    fn a_record_that_is_not_a_record_is_reported() {
        let dir = Dir::new();
        std::fs::write(dir.path(), "not json at all").expect("write a corrupt record");

        let err = NetworkStore::open(dir.path(), me()).expect_err("a corrupt record is not empty");

        assert!(matches!(err, Error::Io(_)), "{err:?}");
    }

    #[test]
    fn an_interrupted_write_leaves_the_old_record_in_place() {
        let dir = Dir::new();
        let first = dir.open();
        fill(&first);

        std::fs::write(
            temp_path(&dir.path()),
            "{\"version\":2,\"network\":\"half-writt",
        )
        .expect("leave a half-written write behind");

        let again = dir.open();
        assert_eq!(
            again.network(),
            first.network(),
            "the old record is the record",
        );
        assert!(
            !temp_path(&dir.path()).exists(),
            "and the leftover goes before anything reads the directory again",
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_change_that_cannot_be_saved_is_not_applied() {
        use std::os::unix::fs::PermissionsExt;

        let dir = Dir::new();
        let first = dir.open();
        fill(&first);
        let before = first.lock().clone();

        std::fs::set_permissions(dir.0.path(), std::fs::Permissions::from_mode(0o500))
            .expect("make the directory unwritable");

        let result = first.merge(&[joined(node(3), 44302, 3)]);

        std::fs::set_permissions(dir.0.path(), std::fs::Permissions::from_mode(0o700))
            .expect("make it writable again");

        let err = result.expect_err("the write cannot succeed");
        assert!(matches!(err, Error::Io(_)), "{err:?}");
        assert_eq!(
            *first.lock(),
            before,
            "the change was not applied, and the counter did not move",
        );
        assert_eq!(
            *dir.open().lock(),
            before,
            "and the file still holds the old record",
        );
    }

    #[test]
    fn members_are_reported_without_a_link() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let network = store.network();
        for member in &network.members {
            assert_eq!(
                member.connection, None,
                "{member:?}: nothing has dialled this member, so nothing may claim a link",
            );
        }
    }

    #[test]
    fn members_are_sorted_by_node_id() {
        let dir = Dir::new();
        let store = dir.open();

        store
            .update(|state| {
                state.entries.push(joined(node(9), 44300, 1));
                state.entries.push(joined(node(1), 44301, 2));
                Ok(())
            })
            .expect("save a record");

        let network = store.network();
        let ids: Vec<_> = network.members.iter().map(|m| m.node).collect();
        let mut sorted = ids.clone();
        sorted.sort();

        assert_eq!(ids, sorted, "{network:?}");
        assert_eq!(
            dir.open().network().members,
            network.members,
            "the file holds them in the same order",
        );
    }

    #[test]
    fn a_record_says_who_is_a_member() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        assert!(store.is_member(node(1)), "the record names this one");
        assert!(store.is_member(node(2)), "and this one");
        assert!(
            !store.is_member(node(3)),
            "a node the record does not name is not a member, however reachable it is",
        );
    }

    #[test]
    fn a_removal_marker_is_kept_and_is_not_a_member() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store
            .update(|state| {
                state.absorb(&[entry(node(1), 44300, Status::Left, 5)]);
                Ok(())
            })
            .expect("record that node 1 left");

        for store in [store, dir.open()] {
            let network = store.network();
            assert!(!network.is_member(node(1)), "not listed: {network:?}");
            assert_eq!(network.members.len(), 1, "{network:?}");
            assert!(!store.is_member(node(1)), "not answered as a member");
            assert_eq!(store.member_addr(node(1)), None, "and not dialled as one");

            let state = store.lock();
            assert!(
                state
                    .entries
                    .iter()
                    .any(|entry| entry.node == node(1) && !entry.is_member()),
                "the marker itself is kept, so a stale list cannot re-add the node: {state:?}",
            );
        }
    }

    #[test]
    fn a_node_that_left_is_not_named_to_a_joiner() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store
            .update(|state| {
                state.absorb(&[entry(node(1), 44300, Status::Left, 5)]);
                Ok(())
            })
            .expect("record that node 1 left");

        let admitted = store
            .accept_join(addr(node(3), 44302), 0)
            .expect("admit a joiner");

        let listed: Vec<NodeId> = admitted
            .others
            .iter()
            .map(|addr| NodeId::from(addr.id))
            .collect();
        assert_eq!(listed, [node(2)], "{admitted:?}");
        assert!(
            admitted
                .entries
                .iter()
                .any(|entry| entry.node == node(1) && !entry.is_member()),
            "but the joiner is handed the marker, so nothing re-adds node 1: {admitted:?}",
        );
    }

    #[test]
    fn each_join_gets_the_next_stamp() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        store.accept_join(addr(node(3), 44302), 0).expect("admit");
        store.accept_join(addr(node(4), 44303), 0).expect("admit");

        let state = store.lock();
        assert_eq!(state.counter, 4, "two changes on top of 2: {state:?}");

        let stamps: Vec<(NodeId, Stamp, Stamp, NodeId)> = state
            .entries
            .iter()
            .filter(|entry| [node(3), node(4)].contains(&entry.node))
            .map(|entry| {
                (
                    entry.node,
                    entry.change.stamp,
                    entry.addr.stamp,
                    entry.change.by,
                )
            })
            .collect();
        let mut expected = vec![(node(3), 3, 3, me()), (node(4), 4, 4, me())];
        expected.sort();

        assert_eq!(
            stamps, expected,
            "the join and its address share the stamp, recorded by this node",
        );
    }

    #[test]
    fn the_counter_moves_past_merged_stamps() {
        let mut state = NetworkState::empty();
        state.counter = 3;

        let mut moved = joined(node(1), 44300, 9);
        moved.addr.stamp = 12;
        state.absorb(&[moved]);
        assert_eq!(state.counter, 12, "past the change and the address");

        state.absorb(&[joined(node(2), 44301, 4)]);
        assert_eq!(state.counter, 12, "and an older stamp never moves it back");

        assert_eq!(
            state.tick(),
            13,
            "so the next change is stamped above them all"
        );
    }

    #[test]
    fn loading_moves_the_counter_past_the_stamps_in_the_file() {
        let dir = Dir::new();
        let store = dir.open();
        store
            .update(|state| {
                state.network = Some(network_id(7));
                state.entries.push(joined(node(1), 44300, 8));
                Ok(())
            })
            .expect("save a counter that is behind its entries");
        assert_eq!(store.lock().counter, 0, "update writes what it was given");

        assert_eq!(dir.open().lock().counter, 8);
    }

    #[test]
    fn the_counter_survives_having_no_network() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store
            .update(|state| {
                state.tick();
                state.tick();
                state.tick();
                state.network = None;
                state.entries.clear();
                Ok(())
            })
            .expect("forget the network");

        assert!(
            dir.path().exists(),
            "a counter above 0 has to be written somewhere"
        );

        let again = dir.open();
        assert_eq!(again.network(), Network::default(), "no network");
        assert_eq!(again.lock().counter, 5, "but the counter it had");
    }

    #[test]
    fn an_older_address_does_not_replace_a_newer_one() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store
            .merge(&[joined(node(1), 45000, 5)])
            .expect("announce node 1 somewhere new");

        store
            .merge(&[joined(node(1), 44999, 3)])
            .expect("merge an older address for it");

        assert_eq!(
            store.member_addr(node(1)),
            Some(addr(node(1), 45000)),
            "the newest address wins",
        );
    }

    #[test]
    fn an_announcement_adds_a_member_and_is_kept() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        store
            .merge(&[joined(node(3), 44302, 3)])
            .expect("save the announced member");

        let network = store.network();
        assert!(
            store.is_member(node(3)),
            "the announced node is a member now"
        );
        assert_eq!(network.members.len(), 3, "{network:?}");
        assert_eq!(
            network.network,
            Some(network_id(7)),
            "and it is still the same network, not a new one",
        );

        assert_eq!(
            dir.open().network(),
            network,
            "an announcement a node did not write down would be gone after a restart",
        );
    }

    #[test]
    fn accepting_a_join_starts_a_network_when_there_is_none() {
        let dir = Dir::new();
        let store = dir.open();

        let admitted = store
            .accept_join(addr(node(1), 44300), 0)
            .expect("admit the first joiner");

        assert_eq!(
            store.network_id(),
            Some(admitted.network),
            "the node is in a network now"
        );
        assert!(
            admitted.others.is_empty(),
            "and it had no other member to tell: {admitted:?}"
        );
        assert!(store.is_member(node(1)), "the joiner is a member");

        assert_eq!(
            dir.open().network(),
            store.network(),
            "a network a node did not write down would be gone after a restart",
        );
    }

    #[test]
    fn accepting_a_join_answers_with_the_other_members_only() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let admitted = store
            .accept_join(addr(node(3), 44302), 0)
            .expect("admit a joiner to a network that already has members");
        let others = &admitted.others;

        assert_eq!(
            admitted.network,
            network_id(7),
            "the network it joined is the one the node was already in",
        );

        let mut listed: Vec<NodeId> = others.iter().map(|addr| NodeId::from(addr.id)).collect();
        let mut others_of = vec![node(1), node(2)];
        listed.sort();
        others_of.sort();

        assert_eq!(
            listed, others_of,
            "the joiner is not listed back to itself: {others:?}",
        );
    }

    #[test]
    fn accepting_a_join_twice_for_the_same_node_lists_it_once() {
        let dir = Dir::new();
        let store = dir.open();

        let first = store
            .accept_join(addr(node(1), 44300), 0)
            .expect("admit a joiner whose answer is lost");
        let again = store
            .accept_join(addr(node(1), 45000), 0)
            .expect("admit the same node again with a new code");
        let others = &again.others;

        assert_eq!(
            first.network, again.network,
            "the same network, not a second one"
        );
        assert_eq!(
            store.network().members.len(),
            1,
            "listed once: {:?}",
            store.network()
        );

        assert_eq!(
            store.member_addr(node(1)),
            Some(addr(node(1), 45000)),
            "and on the address it joined from",
        );
        assert!(
            others.is_empty(),
            "the node still has no other member: {others:?}"
        );
    }

    #[test]
    fn accepting_a_join_from_a_node_that_left_makes_it_a_member_again() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store
            .update(|state| {
                state.absorb(&[entry(node(1), 44300, Status::Left, 50)]);
                Ok(())
            })
            .expect("record that node 1 left");

        store
            .accept_join(addr(node(1), 45000), 0)
            .expect("admit it again");

        assert!(store.is_member(node(1)), "{:?}", store.network());
        let state = store.lock();
        let entry = state
            .entries
            .iter()
            .find(|entry| entry.node == node(1))
            .expect("listed");
        assert_eq!(entry.change.stamp, 51, "above the leave: {entry:?}");
    }

    #[test]
    fn accepting_a_join_stamps_it_above_the_joiners_counter() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let admitted = store
            .accept_join(addr(node(3), 44302), 10)
            .expect("admit a joiner whose counter is ahead of this node's");

        assert_eq!(admitted.joined.change.stamp, 11, "{admitted:?}");
        assert_eq!(admitted.joined.addr.stamp, 11, "{admitted:?}");
        assert_eq!(admitted.joined.change.by, me(), "recorded by this node");
        assert_eq!(admitted.counter, 11, "and this node's counter is there now");

        let elsewhere = membership::merge(
            &[entry(node(3), 44302, Status::Left, 10)],
            std::slice::from_ref(&admitted.joined),
        );
        assert!(elsewhere[0].is_member(), "{elsewhere:?}");
    }

    #[test]
    fn accepting_a_join_stamps_it_above_this_nodes_counter() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let admitted = store
            .accept_join(addr(node(3), 44302), 0)
            .expect("admit a joiner that has never stamped anything");

        assert_eq!(admitted.joined.change.stamp, 3, "{admitted:?}");
    }

    #[test]
    fn accepting_a_join_hands_over_the_whole_record() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let admitted = store.accept_join(addr(node(3), 44302), 0).expect("admit");

        assert_eq!(admitted.entries, store.lock().entries);
        assert!(admitted.entries.contains(&admitted.joined), "{admitted:?}");
    }

    #[test]
    fn a_late_older_announcement_does_not_re_add_a_node_that_left() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store
            .merge(&[entry(node(3), 44302, Status::Left, 5)])
            .expect("hear that node 3 left");

        store
            .merge(&[joined(node(3), 44302, 3)])
            .expect("hear the older join late");

        assert!(!store.is_member(node(3)), "{:?}", store.network());
        assert_eq!(store.lock().counter, 5, "nothing above 5 was heard");
    }

    #[test]
    fn an_announcement_keeps_its_stamp_and_moves_the_counter_past_it() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let mut announced = joined(node(3), 44302, 9);
        announced.change.by = node(1);
        store
            .merge(std::slice::from_ref(&announced))
            .expect("hear of a join");

        let state = store.lock();
        assert!(state.entries.contains(&announced), "{state:?}");
        assert_eq!(state.counter, 9, "{state:?}");
    }

    #[test]
    fn an_entry_about_this_node_is_dropped_but_its_stamp_counts() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        store
            .merge(&[joined(me(), 44399, 12)])
            .expect("hear about this node");

        let state = store.lock();
        assert!(
            state.entries.iter().all(|entry| entry.node != me()),
            "{state:?}"
        );
        assert_eq!(state.counter, 12, "{state:?}");
    }

    #[test]
    fn recording_a_join_keeps_every_member_it_was_told_with_its_address() {
        let dir = Dir::new();
        let store = dir.open();

        let told = [joined(node(1), 44300, 3), joined(node(2), 44301, 4)];
        store
            .record_join(network_id(7), 4, &told)
            .expect("record the join");

        let network = store.network();
        assert_eq!(network.network, Some(network_id(7)));
        assert_eq!(store.member_addr(node(1)), Some(addr(node(1), 44300)));
        assert_eq!(
            store.member_addr(node(2)),
            Some(addr(node(2), 44301)),
            "the addresses are what makes a member dialable after a restart",
        );
        let mut sorted = told.to_vec();
        sorted.sort_by_key(|entry| entry.node);
        assert_eq!(
            store.lock().entries,
            sorted,
            "with the stamps they came with"
        );

        assert_eq!(dir.open().network(), network);
    }

    #[test]
    fn recording_a_join_merges_the_inviters_state() {
        let dir = Dir::new();
        let store = dir.open();

        let told = [
            joined(node(1), 44300, 3),
            entry(node(2), 44301, Status::Left, 40),
            joined(me(), 44399, 41),
        ];
        store
            .record_join(network_id(7), 41, &told)
            .expect("record the join");

        let mut kept = told[..2].to_vec();
        kept.sort_by_key(|entry| entry.node);
        let state = store.lock();
        assert_eq!(state.entries, kept, "the marker is kept, this node is not");
        assert_eq!(state.counter, 41, "past every stamp it was told: {state:?}");
        drop(state);

        store
            .record_join(network_id(7), 60, &[])
            .expect("hear an inviter's counter");
        assert_eq!(
            store.lock().counter,
            60,
            "and past the inviter's counter itself"
        );
    }

    #[test]
    fn recording_a_join_into_another_network_is_refused_and_changes_nothing() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        let before = store.lock().clone();

        let err = store
            .record_join(network_id(9), 9, &[joined(node(4), 44303, 9)])
            .expect_err("this node is already in a network");

        assert!(
            matches!(err, Error::AlreadyInNetwork { network } if network == network_id(7)),
            "the refusal names the network this node is in: {err:?}",
        );
        assert_eq!(
            *store.lock(),
            before,
            "and the record is as it was, counter included"
        );
    }

    #[test]
    fn an_announcement_moves_a_member_rather_than_duplicating_it() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        store
            .merge(&[joined(node(1), 45000, 3)])
            .expect("announce a member that is already a member");

        assert_eq!(store.lock().entries.len(), 2, "one entry per node");
        assert_eq!(
            store.member_addr(node(1)),
            Some(addr(node(1), 45000)),
            "and it is listed where it was just announced, not where it used to be",
        );
    }

    #[test]
    fn a_members_hello_for_this_network_is_welcomed() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        let before = store.lock().clone();

        let greeting = store
            .greet(network_id(7), node(1), 9)
            .expect("answer a hello");

        assert_eq!(
            greeting,
            Greeting::Welcome {
                network: network_id(7),
                counter: 2
            }
        );
        assert_eq!(
            *store.lock(),
            before,
            "the sync is what merges, not the hello"
        );
    }

    #[test]
    fn a_strangers_hello_for_this_network_is_refused() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let greeting = store
            .greet(network_id(7), node(9), 0)
            .expect("answer a hello");

        assert_eq!(greeting, Greeting::NotMember);
    }

    #[test]
    fn a_hello_for_another_network_is_answered_with_a_new_stamp() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        assert_eq!(
            store.greet(network_id(8), node(1), 9).expect("answer"),
            Greeting::NotInNetwork { counter: 10 },
            "above the dialler's counter",
        );
        assert_eq!(
            store.greet(network_id(8), node(1), 0).expect("answer"),
            Greeting::NotInNetwork { counter: 11 },
            "and above this node's own",
        );
        assert_eq!(dir.open().lock().counter, 11, "and kept");
    }

    #[test]
    fn a_node_in_no_network_answers_every_hello_with_a_new_stamp() {
        let dir = Dir::new();
        let store = dir.open();

        assert_eq!(
            store.greet(network_id(7), node(1), 4).expect("answer"),
            Greeting::NotInNetwork { counter: 5 },
        );
        assert_eq!(store.network_id(), None, "still in no network");
    }

    #[test]
    fn a_counter_at_the_top_stays_there() {
        let dir = Dir::new();
        let store = dir.open();

        assert_eq!(
            store
                .greet(network_id(7), node(1), Stamp::MAX)
                .expect("answer"),
            Greeting::NotInNetwork {
                counter: Stamp::MAX
            },
        );
    }

    #[test]
    fn a_sync_merges_and_answers_with_the_merged_state() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let theirs = [joined(node(3), 44302, 6), joined(me(), 44399, 8)];
        let (counter, entries) = store
            .sync(network_id(7), node(9), 5, &theirs, &addr(node(9), 44309))
            .expect("save the sync")
            .expect("the same network");

        assert_eq!(counter, 8, "past every stamp heard");
        assert_eq!(entries, store.lock().entries, "the merged state");
        assert!(store.is_member(node(3)), "{:?}", store.network());
        assert!(
            entries.iter().all(|entry| entry.node != me()),
            "and nothing about this node itself: {entries:?}"
        );
        assert_eq!(dir.open().lock().counter, 8, "written down");
    }

    #[test]
    fn a_sync_for_another_network_is_not_merged() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        let before = store.lock().clone();

        let merged = store
            .sync(
                network_id(8),
                node(1),
                50,
                &[joined(node(3), 44302, 6)],
                &addr(node(1), 45000),
            )
            .expect("nothing to save");

        assert_eq!(merged, None);
        assert_eq!(*store.lock(), before, "counter included");
    }

    #[test]
    fn the_state_to_sync_is_the_whole_record() {
        let dir = Dir::new();
        let store = dir.open();
        assert_eq!(
            store.sync_state(),
            None,
            "nothing to sync without a network"
        );

        fill(&store);
        let state = store.lock().clone();
        assert_eq!(
            store.sync_state(),
            Some((network_id(7), state.counter, state.entries)),
        );
    }

    #[test]
    fn a_member_that_says_it_left_is_recorded_as_left() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        store.record_left(node(1), 30).expect("record the leave");

        assert!(!store.is_member(node(1)), "{:?}", store.network());
        let state = store.lock();
        let entry = state
            .entries
            .iter()
            .find(|entry| entry.node == node(1))
            .expect("kept as a removal marker");
        assert_eq!(
            entry.change,
            Change {
                stamp: 30,
                by: node(1),
                status: Status::Left
            }
        );
        assert_eq!(entry.addr.addr, addr(node(1), 44300), "{entry:?}");
        assert_eq!(state.counter, 30, "past the stamp it was given");
    }

    #[test]
    fn a_leave_is_stamped_with_the_next_counter_value() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let (left, mut members) = store
            .stamp_leave()
            .expect("save the counter")
            .expect("in a network");
        members.sort_by_key(|member| member.id);
        let mut expected = [addr(node(1), 44300), addr(node(2), 44301)];
        expected.sort_by_key(|member| member.id);

        assert_eq!(
            left,
            Change {
                stamp: 3,
                by: me(),
                status: Status::Left
            }
        );
        assert_eq!(members, expected);
        assert_eq!(dir.open().lock().counter, 3, "kept");
        assert_eq!(
            store.network_id(),
            Some(network_id(7)),
            "still in the network"
        );
    }

    #[test]
    fn a_leave_is_told_to_members_only() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store.record_left(node(1), 5).expect("record a leave");

        let (_, members) = store.stamp_leave().expect("save").expect("in a network");

        assert_eq!(members, [addr(node(2), 44301)]);
    }

    #[test]
    fn a_node_in_no_network_stamps_no_leave() {
        let dir = Dir::new();
        let store = dir.open();

        assert_eq!(store.stamp_leave().expect("nothing to save"), None);
        assert_eq!(store.counter(), 0);
        assert!(!dir.path().exists(), "nothing written");
    }

    #[test]
    fn forgetting_the_network_keeps_only_the_counter() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store.stamp_leave().expect("save").expect("in a network");

        store.forget_network().expect("save");

        let state = dir.open().lock().clone();
        assert_eq!(state.network, None);
        assert!(state.entries.is_empty(), "{state:?}");
        assert_eq!(state.counter, 3);
    }

    fn entry_for(store: &NetworkStore, node: NodeId) -> Option<Entry> {
        store
            .lock()
            .entries
            .iter()
            .find(|entry| entry.node == node)
            .cloned()
    }

    #[test]
    fn a_senders_own_address_replaces_an_older_one() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        let before = entry_for(&store, node(1)).expect("an entry");

        store
            .sync(network_id(7), node(1), 5, &[], &addr(node(1), 45000))
            .expect("save")
            .expect("the same network");

        let after = entry_for(&dir.open(), node(1)).expect("an entry");
        assert_eq!(
            after.addr,
            Addr {
                stamp: 5,
                addr: addr(node(1), 45000)
            }
        );
        assert_eq!(after.change, before.change, "membership is not an address");
    }

    #[test]
    fn a_senders_address_does_not_replace_a_newer_one() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store
            .merge(&[joined(node(1), 46000, 9)])
            .expect("a newer address");

        store
            .sync(network_id(7), node(1), 5, &[], &addr(node(1), 45000))
            .expect("save")
            .expect("the same network");

        assert_eq!(
            entry_for(&store, node(1)).expect("an entry").addr.addr,
            addr(node(1), 46000)
        );
    }

    #[test]
    fn an_address_naming_another_node_is_ignored() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        let before = store.lock().entries.clone();

        store
            .sync(network_id(7), node(1), 5, &[], &addr(node(2), 45000))
            .expect("save")
            .expect("the same network");

        assert_eq!(store.lock().entries, before);
    }

    #[test]
    fn an_address_with_nothing_to_dial_is_ignored() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        let before = store.lock().entries.clone();

        store
            .sync(
                network_id(7),
                node(1),
                5,
                &[],
                &EndpointAddr::new(node(1).into()),
            )
            .expect("save")
            .expect("the same network");

        assert_eq!(store.lock().entries, before);
    }

    #[test]
    fn an_address_for_a_node_with_no_entry_adds_nothing() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        store
            .sync(network_id(7), node(3), 5, &[], &addr(node(3), 45000))
            .expect("save")
            .expect("the same network");

        assert_eq!(entry_for(&store, node(3)), None);
    }

    #[test]
    fn advertising_a_new_address_moves_the_counter() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        assert_eq!(store.counter(), 2);

        store.advertise(&addr(me(), 40000)).expect("save");
        assert_eq!(store.counter(), 3, "the first address this run is new");
        assert_eq!(dir.open().lock().counter, 3, "kept");

        store
            .advertise(&addr(me(), 40000))
            .expect("nothing to save");
        assert_eq!(store.counter(), 3, "the same address again");

        store.advertise(&addr(me(), 40001)).expect("save");
        assert_eq!(store.counter(), 4, "a new one");
    }

    #[test]
    fn the_members_to_sync_with_are_the_members_of_this_network() {
        let dir = Dir::new();
        let store = dir.open();
        assert!(store.members_to_sync().is_empty(), "no network");

        fill(&store);
        store.record_left(node(2), 5).expect("a leave");
        assert_eq!(store.members_to_sync(), [addr(node(1), 44300)]);

        store
            .update(|state| {
                state.network = None;
                Ok(())
            })
            .expect("save");
        assert!(
            store.members_to_sync().is_empty(),
            "no network, with entries"
        );
    }

    #[test]
    fn a_removed_member_is_not_a_member() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        let entries = store.lock().entries.clone();

        assert_eq!(store.remove(node(1)).expect("save"), Removal::Removed);

        for store in [store, dir.open()] {
            assert!(store.is_removed(node(1)));
            assert!(!store.is_member(node(1)));
            assert_eq!(store.member_addr(node(1)), None);
            assert_eq!(store.membership(node(1)), None);
            assert_eq!(store.members_to_sync(), [addr(node(2), 44301)]);
            let listed: Vec<NodeId> = store.network().members.iter().map(|m| m.node).collect();
            assert_eq!(listed, [node(2)]);
            assert_eq!(
                store.lock().entries,
                entries,
                "the entries are kept as they were"
            );
            assert_eq!(store.removals(), Some((network_id(7), vec![node(1)])));
        }
    }

    #[test]
    fn a_removed_members_hello_is_refused() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store.remove(node(1)).expect("save");

        assert_eq!(
            store.greet(network_id(7), node(1), 0).expect("answer"),
            Greeting::NotMember
        );
    }

    #[test]
    fn remove_refuses_no_network_itself_and_non_members() {
        let dir = Dir::new();
        let store = dir.open();
        assert_eq!(store.remove(me()).expect("nothing"), Removal::NotInNetwork);
        assert_eq!(
            store.remove(node(1)).expect("nothing"),
            Removal::NotInNetwork
        );
        assert!(!dir.path().exists(), "nothing written");

        fill(&store);
        store.record_left(node(2), 5).expect("a leave");
        let before = store.lock().clone();

        assert_eq!(store.remove(me()).expect("nothing"), Removal::Itself);
        assert_eq!(store.remove(node(9)).expect("nothing"), Removal::NotMember);
        assert_eq!(store.remove(node(2)).expect("nothing"), Removal::NotMember);
        assert_eq!(*store.lock(), before);

        store.remove(node(1)).expect("save");
        assert_eq!(store.remove(node(1)).expect("nothing"), Removal::NotMember);
    }

    #[test]
    fn a_removed_node_is_not_admitted() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store.remove(node(1)).expect("save");
        let before = store.lock().clone();

        let err = store
            .accept_join(addr(node(1), 45000), 99)
            .expect_err("removed for good");

        assert!(
            matches!(err, Error::Removed { node } if node == me()),
            "{err:?}"
        );
        assert_eq!(*store.lock(), before);
    }

    #[test]
    fn a_later_join_does_not_undo_a_removal() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store.remove(node(1)).expect("save");

        let mut rejoined = joined(node(1), 45000, 50);
        rejoined.change.by = node(2);
        store.merge(&[rejoined]).expect("hear of the join");

        assert!(!store.is_member(node(1)), "{:?}", store.network());
    }

    #[test]
    fn removals_are_learned_from_members_only() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        assert_eq!(
            store
                .learn_removals(network_id(8), node(1), &[node(2)])
                .expect("nothing"),
            None,
            "another network",
        );
        assert_eq!(
            store
                .learn_removals(network_id(7), node(9), &[node(2)])
                .expect("nothing"),
            None,
            "a stranger",
        );
        assert!(store.is_member(node(2)));

        assert_eq!(
            store
                .learn_removals(network_id(7), node(1), &[node(2), node(5), me()])
                .expect("save"),
            Some(vec![node(2), node(5)]),
            "this node's own removal is not kept",
        );
        assert!(!store.is_member(node(2)));
        assert!(!store.is_removed(me()));

        assert_eq!(
            store
                .learn_removals(network_id(7), node(1), &[node(2)])
                .expect("nothing"),
            Some(vec![]),
            "nothing new",
        );

        assert_eq!(
            store
                .learn_removals(network_id(7), node(2), &[node(1)])
                .expect("nothing"),
            None,
        );
        assert!(store.is_member(node(1)));
        assert_eq!(dir.open().removals(), store.removals(), "kept on disk");
    }

    #[test]
    fn the_record_lists_removals_only_when_there_are_some() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        let value: serde_json::Value = serde_json::from_str(&dir.text()).expect("JSON");
        assert!(value.get("removed").is_none(), "{value}");

        store.remove(node(1)).expect("save");
        let value: serde_json::Value = serde_json::from_str(&dir.text()).expect("JSON");
        assert_eq!(value["version"].as_u64(), Some(2));
        assert_eq!(
            value["removed"],
            serde_json::json!([node(1).to_string()]),
            "{value}"
        );
    }

    #[test]
    fn forgetting_the_network_forgets_its_removals() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store.remove(node(1)).expect("save");

        store.forget_network().expect("save");

        assert_eq!(store.removals(), None);
        assert!(!dir.open().is_removed(node(1)));
    }
}
