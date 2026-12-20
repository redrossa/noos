use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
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
    sync::Notify,
    task::JoinSet,
    time::{Instant, timeout},
};

use crate::{
    Error, NetworkId, NodeId, Result, SocketName, frame, fs,
    key_exchange::{self, Dialled},
    membership::{Change, Stamp, Status},
    network_store::NetworkStore,
    sockets::ExposedStore,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub name: SocketName,
    pub port: Option<u16>,
    pub nodes: Vec<NodeId>,
}

pub(crate) const SERVICES_ALPN: &[u8] = b"noos/services/1";

const TICK: Duration = Duration::from_secs(1);

const RETRY: Duration = Duration::from_secs(2);

const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

const CLOSE_DONE: VarInt = VarInt::from_u32(0);

const FILE_VERSION: u32 = 1;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Times {
    events: Vec<EventWire>,
}

#[derive(Debug, Serialize, Deserialize)]
struct EventWire {
    name: String,
    at: u64,
    node: [u8; 32],
    exposed: bool,
    port: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Event {
    at: u64,
    node: NodeId,
    exposed: bool,
    port: Option<u16>,
}

impl Event {
    fn key(&self) -> (u64, NodeId) {
        (self.at, self.node)
    }
}

fn keep_newer(events: &mut BTreeMap<SocketName, Event>, name: SocketName, event: Event) -> bool {
    match events.get(&name) {
        Some(kept) if kept.key() >= event.key() => false,
        _ => {
            events.insert(name, event);
            true
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
enum ServicesMessage {
    Names {
        network: [u8; NetworkId::LEN],
        names: Vec<String>,
    },
    Answer {
        names: Vec<String>,
    },
}

#[derive(Debug)]
pub(crate) struct ServicesStore {
    path: PathBuf,
    exposed: Arc<ExposedStore>,
    this: NodeId,
    times: bool,
    kept: Mutex<Kept>,
    changed: Notify,
}

#[derive(Debug, Default)]
struct Kept {
    received: BTreeMap<NodeId, Received>,
    events: BTreeMap<SocketName, Event>,
    given: HashMap<(NodeId, Change), u64>,
    generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Received {
    join: Change,
    names: BTreeSet<SocketName>,
    stamped: bool,
}

#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    members: Vec<StoredMember>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    events: Vec<StoredEvent>,
}

#[derive(Serialize, Deserialize)]
struct StoredMember {
    id: EndpointId,
    join: StoredJoin,
    names: Vec<String>,
    #[serde(default)]
    stamped: bool,
}

#[derive(Serialize, Deserialize)]
struct StoredEvent {
    name: String,
    at: u64,
    node: EndpointId,
    exposed: bool,
    #[serde(default)]
    port: Option<u16>,
}

#[derive(Serialize, Deserialize)]
struct StoredJoin {
    stamp: Stamp,
    by: EndpointId,
}

impl ServicesStore {
    pub(crate) fn open(
        path: PathBuf,
        exposed: Arc<ExposedStore>,
        this: NodeId,
        times: bool,
    ) -> ServicesStore {
        let _ = fs::remove_if_present(&temp_path(&path));
        let (received, events) = read_file(&path).unwrap_or_default();

        ServicesStore {
            path,
            exposed,
            this,
            times,
            kept: Mutex::new(Kept {
                received,
                events,
                ..Kept::default()
            }),
            changed: Notify::new(),
        }
    }

    pub(crate) fn changed(&self) {
        self.lock().generation += 1;
        self.changed.notify_one();
    }

    fn own(&self, network: &NetworkStore) -> (u64, Vec<String>, Times) {
        let generation = self.lock().generation;
        let names = self
            .exposed
            .list()
            .into_iter()
            .map(|exposed| exposed.name.to_string())
            .collect();
        let events = self
            .view(network)
            .into_iter()
            .map(|(name, event)| EventWire {
                name: name.to_string(),
                at: event.at,
                node: *EndpointId::from(event.node).as_bytes(),
                exposed: event.exposed,
                port: event.port,
            })
            .collect();
        (generation, names, Times { events })
    }

    fn generation(&self) -> u64 {
        self.lock().generation
    }

    fn view(&self, network: &NetworkStore) -> BTreeMap<SocketName, Event> {
        if !self.times {
            return BTreeMap::new();
        }

        let members: HashSet<NodeId> = network
            .members_with_joins()
            .into_iter()
            .map(|(addr, _)| NodeId::from(addr.id))
            .collect();
        let mut view: BTreeMap<SocketName, Event> = self
            .lock()
            .events
            .iter()
            .filter(|(_, event)| members.contains(&event.node))
            .map(|(name, event)| (name.clone(), *event))
            .collect();

        let (exposed, unexposed) = self.exposed.times();
        let ports = self.exposed.ports();
        let own = exposed
            .into_iter()
            .map(|(name, at)| (name.clone(), at, true, ports.get(&name).copied()))
            .chain(
                unexposed
                    .into_iter()
                    .map(|(name, at)| (name, at, false, None)),
            );
        for (name, at, exposed, port) in own {
            let event = Event {
                at,
                node: self.this,
                exposed,
                port,
            };
            keep_newer(&mut view, name, event);
        }

        view
    }

    pub(crate) fn report(&self, network: &NetworkStore) -> Vec<Service> {
        let mut services: BTreeMap<SocketName, (Option<u16>, Vec<NodeId>)> = BTreeMap::new();
        for (name, event) in self.view(network) {
            if event.exposed {
                services.insert(name, (event.port, vec![event.node]));
            }
        }

        let mut older: BTreeMap<SocketName, BTreeSet<NodeId>> = BTreeMap::new();
        if !self.times {
            for exposed in self.exposed.list() {
                older.entry(exposed.name).or_default().insert(self.this);
            }
        }
        let kept = self.lock();
        for (addr, join) in network.members_with_joins() {
            let node = NodeId::from(addr.id);
            let Some(received) = kept.received.get(&node).filter(|got| got.join == join) else {
                continue;
            };
            if !received.stamped {
                for name in &received.names {
                    older.entry(name.clone()).or_default().insert(node);
                }
            }
        }
        for (name, nodes) in older {
            services
                .entry(name)
                .or_insert_with(|| (None, nodes.into_iter().collect()));
        }

        services
            .into_iter()
            .map(|(name, (port, nodes))| Service { name, port, nodes })
            .collect()
    }

    pub(crate) fn settle(&self, network: &NetworkStore) {
        if !self.times {
            return;
        }

        let (exposed, _) = self.exposed.times();
        let ports = self.exposed.ports();
        let view = self.view(network);
        let mut gave_up = false;
        for (name, at) in exposed {
            let mine = Event {
                at,
                node: self.this,
                exposed: true,
                port: ports.get(&name).copied(),
            };
            let beaten = view.get(&name).is_some_and(|newest| *newest != mine);
            if beaten && self.exposed.give_up(&name, at).unwrap_or(false) {
                gave_up = true;
            }
        }
        if gave_up {
            self.changed();
        }
    }

    fn receive(&self, node: NodeId, join: Change, names: &[String], times: Option<Times>) {
        let times = times.filter(|_| self.times);
        let stamped = times.is_some();
        let names = names.iter().filter_map(|name| name.parse().ok()).collect();
        let received = Received {
            join,
            names,
            stamped,
        };

        let mut kept = self.lock();
        let mut changed = false;
        for event in times.map_or_default(|times| times.events) {
            let (Ok(name), Ok(id)) = (event.name.parse(), EndpointId::from_bytes(&event.node))
            else {
                continue;
            };
            let about = NodeId::from(id);
            if about == self.this {
                continue;
            }
            let event = Event {
                at: event.at,
                node: about,
                exposed: event.exposed,
                port: event.port,
            };
            changed |= keep_newer(&mut kept.events, name, event);
        }
        if kept.received.get(&node) != Some(&received) {
            kept.received.insert(node, received);
            changed = true;
        }
        if changed {
            self.save(&kept);
        }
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
        let before = kept.received.len();
        kept.received
            .retain(|node, received| members.get(node) == Some(&received.join));
        kept.given
            .retain(|(node, join), _| members.get(node) == Some(join));
        if kept.received.len() != before {
            self.save(&kept);
        }
    }

    pub(crate) fn forget_all(&self) {
        let mut kept = self.lock();
        kept.given.clear();
        if kept.received.is_empty() && kept.events.is_empty() {
            return;
        }
        kept.received.clear();
        kept.events.clear();
        self.save(&kept);
    }

    fn save(&self, kept: &Kept) {
        let _ = write_file(&self.path, &kept.received, &kept.events);
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("services store lock")
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ServicesHandler {
    network: Arc<NetworkStore>,
    services: Arc<ServicesStore>,
    endpoint: Endpoint,
    dialled: Dialled,
}

impl ServicesHandler {
    pub(crate) fn new(
        network: Arc<NetworkStore>,
        services: Arc<ServicesStore>,
        endpoint: Endpoint,
        dialled: Dialled,
    ) -> Self {
        Self {
            network,
            services,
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
            self.services.prune(&joins);
            self.services.settle(&self.network);
            not_before.retain(|node, _| joins.contains_key(node));

            let now = Instant::now();
            let generation = self.services.generation();
            for (addr, join) in members {
                let node = NodeId::from(addr.id);
                let waiting = not_before.get(&node).is_some_and(|at| *at > now);
                if waiting
                    || dialling.contains(&node)
                    || self.services.given(node, join, generation)
                {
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
                () = self.services.changed.notified() => (),
            }
        }
    }

    async fn exchange(&self, member: EndpointAddr, join: Change) -> Option<()> {
        let node = NodeId::from(member.id);
        let network = self.network.network_id()?;

        let connection =
            key_exchange::connect(&self.endpoint, &self.dialled, member, SERVICES_ALPN)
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
        let (generation, names, times) = self.services.own(&self.network);
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        let message = ServicesMessage::Names {
            network: *network.as_bytes(),
            names,
        };
        self.send(&mut send, &message, &times).await.ok()?;
        send.finish().ok()?;

        let Some((ServicesMessage::Answer { names }, times)) =
            frame::recv_with_tail(&mut recv).await.ok()?
        else {
            return None;
        };

        if self.network.membership(node) != Some(join) {
            return None;
        }
        self.services.receive(node, join, &names, times);
        self.services.mark_given(node, join, generation);
        self.services.settle(&self.network);

        Some(())
    }

    async fn send(
        &self,
        send: &mut iroh::endpoint::SendStream,
        message: &ServicesMessage,
        times: &Times,
    ) -> Result<()> {
        if self.services.times {
            frame::send_with_tail(send, message, times).await
        } else {
            frame::send(send, message).await
        }
    }

    async fn answer(&self, connection: &Connection) -> Result<(), AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        let Ok((mut send, mut recv)) = connection.accept_bi().await else {
            return Ok(());
        };
        let message = frame::recv_with_tail(&mut recv)
            .await
            .map_err(AcceptError::from_err)?;
        let Some((ServicesMessage::Names { network, names }, times)) = message else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };

        let same_network = self.network.network_id() == Some(NetworkId::from_bytes(network));
        let join = self.network.membership(remote).filter(|_| same_network);
        let Some(join) = join else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };
        self.services.receive(remote, join, &names, times);
        self.services.settle(&self.network);

        let (generation, names, times) = self.services.own(&self.network);
        self.send(&mut send, &ServicesMessage::Answer { names }, &times)
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;
        self.services.mark_given(remote, join, generation);

        Ok(())
    }
}

impl ProtocolHandler for ServicesHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let answered = timeout(EXCHANGE_LIMIT, self.answer(&connection)).await;
        if let Ok(Err(err)) = answered {
            return Err(err);
        }

        let _ = timeout(EXCHANGE_LIMIT, connection.closed()).await;

        Ok(())
    }
}

fn read_file(path: &Path) -> Option<(BTreeMap<NodeId, Received>, BTreeMap<SocketName, Event>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let stored: StoredFile = serde_json::from_str(&text).ok()?;
    if stored.version != FILE_VERSION {
        return None;
    }

    let received = stored
        .members
        .into_iter()
        .map(|member| {
            let join = Change {
                stamp: member.join.stamp,
                by: NodeId::from(member.join.by),
                status: Status::Joined,
            };
            let names = member
                .names
                .iter()
                .filter_map(|name| name.parse().ok())
                .collect();
            let received = Received {
                join,
                names,
                stamped: member.stamped,
            };
            (NodeId::from(member.id), received)
        })
        .collect();
    let events = stored
        .events
        .into_iter()
        .filter_map(|event| {
            let name = event.name.parse().ok()?;
            let event = Event {
                at: event.at,
                node: NodeId::from(event.node),
                exposed: event.exposed,
                port: event.port,
            };
            Some((name, event))
        })
        .collect();

    Some((received, events))
}

fn write_file(
    path: &Path,
    received: &BTreeMap<NodeId, Received>,
    events: &BTreeMap<SocketName, Event>,
) -> Result<()> {
    if received.is_empty() && events.is_empty() {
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
                names: received.names.iter().map(SocketName::to_string).collect(),
                stamped: received.stamped,
            })
            .collect(),
        events: events
            .iter()
            .map(|(name, event)| StoredEvent {
                name: name.to_string(),
                at: event.at,
                node: event.node.into(),
                exposed: event.exposed,
                port: event.port,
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
mod tests {
    use tempfile::TempDir;

    use super::*;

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
    fn a_members_names_are_kept_across_a_reopen() {
        let dir = TempDir::new().expect("a temp dir");
        let path = dir.path().join("services.json");
        let exposed = Arc::new(
            ExposedStore::open(dir.path().join("exposed.json"), &dir.path().join("noos"))
                .expect("an exposed store"),
        );
        let (this, member) = (node(1), node(2));
        let store = ServicesStore::open(path.clone(), Arc::clone(&exposed), this, true);
        store.receive(
            member,
            joined(this),
            &["web".to_owned(), "Not A Name".to_owned(), "db".to_owned()],
            Some(Times {
                events: vec![
                    EventWire {
                        name: "web".to_owned(),
                        at: 3,
                        node: *EndpointId::from(member).as_bytes(),
                        exposed: true,
                        port: Some(6789),
                    },
                    EventWire {
                        name: "old".to_owned(),
                        at: 4,
                        node: *EndpointId::from(member).as_bytes(),
                        exposed: false,
                        port: None,
                    },
                    EventWire {
                        name: "db".to_owned(),
                        at: 5,
                        node: *EndpointId::from(this).as_bytes(),
                        exposed: true,
                        port: None,
                    },
                ],
            }),
        );

        let reopened = ServicesStore::open(path, exposed, this, true);
        let kept = reopened.lock();
        let received = kept
            .received
            .get(&member)
            .expect("the member's names are kept");
        let names: Vec<String> = received.names.iter().map(SocketName::to_string).collect();
        assert_eq!(names, ["db", "web"]);
        assert!(received.stamped, "and that it gave times");
        let events: Vec<(String, u64, bool, Option<u16>)> = kept
            .events
            .iter()
            .map(|(name, event)| (name.to_string(), event.at, event.exposed, event.port))
            .collect();
        assert_eq!(
            events,
            [
                ("old".to_owned(), 4, false, None),
                ("web".to_owned(), 3, true, Some(6789))
            ]
        );
    }
}
