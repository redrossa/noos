//! The names the nodes of a network expose, and how members give each other theirs.
//!
//! # The problem
//!
//! `noos forward <NAME>` with no node ID goes to whichever node exposes the name, and
//! `noos services` lists who exposes what. A node knows only its own names, so each member has
//! to give the others its names, and a node has to keep what it was given: a member that is
//! offline is still listed, with the names it last gave.
//!
//! # Who gives what to whom
//!
//! Names only, never the paths or TCP addresses behind them: those stay on the node that exposes
//! them, which is the only one that connects to them (see [`sockets`](crate::sockets)). A member's
//! names come only from that member, on a connection iroh authenticated as it, and the message
//! names no node, so a member can't pass on what a third gave it, though it passes on when each
//! name was exposed or unexposed (see [who has a name](self#who-has-a-name)). A node gives its names only to
//! the nodes its record lists as members, by dialling them, and takes a member's only from a
//! node its record lists, on a connection that claims its own network.
//!
//! # The protocol
//!
//! `noos/services/1`, apart from the other protocols so that a node on noos 0.1.15 or earlier,
//! which doesn't speak it, simply refuses the dial and nothing else changes for it:
//!
//! ```text
//! dialler                                answerer
//! Names { network, names }         ->    keeps them, the dialler being a member, then
//!                                  <-    Answer { names }
//! ```
//!
//! An answerer that doesn't take them closes the connection with a reason, and sends nothing.
//!
//! After each message, in the same frame, a node on this release adds the newest event it knows
//! for each name, its own included: which node exposed or unexposed it, when, and the port of the
//! TCP address it exposed it at, when it did ([`Times`]). A
//! node on noos 0.1.37 or earlier reads the message and leaves the rest of the frame unread, and
//! sends nothing after its own, which is how a node knows a member is on such a release.
//!
//! # Who has a name
//!
//! A name is exposed on one node at a time: the one that exposed it last, by the clock of the
//! node that exposed it, and of two at the same time, the greater node ID. So exposing a name a
//! member exposes takes it over, and that member, once it hears of it, stops exposing it (see
//! [`ExposedStore::give_up`]). A name unexposed later than another node exposed it is given up
//! there too, so the node it was taken from doesn't get it back.
//!
//! Each node keeps the newest event it knows for each name and passes it on, so a member that was
//! offline hears of a takeover from any member that knows of it, not only from the node that
//! took the name. Events, unlike names, may come from a member about another: a node keeps them
//! only about the nodes its record lists as members, and never about itself, whose own are the
//! ones it holds.
//!
//! A member on noos 0.1.37 or earlier gives no times and gives nothing up. Its names are used only
//! while no node on this release exposes the same name, and several such members that expose the
//! same name are all listed, as that release lists them.
//!
//! # When it happens
//!
//! A node gives its names to each member it hasn't given its current names to, under that
//! member's current join. One exchange covers both directions. So:
//!
//! - a node that starts has given nobody its names, and dials every member;
//! - a node whose names change, with `noos expose` or `noos unexpose`, dials every member at
//!   once, well within the 10 seconds a member has to see the change;
//! - a member that joins again has a new join, and is dialled again;
//! - a member that can't be reached is tried again every [`RETRY`], every [`TICK`] at most.
//!
//! # What is kept
//!
//! Each member's names under the join it gave them in, in memory and in
//! [`Config::services_path`](crate::Config::services_path), so they survive a restart. They are
//! listed only while that member is a member by that same join: a member that leaves or is
//! removed is forgotten, and one that joins again is listed with no names until it gives them
//! again. Leaving forgets every member's.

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

/// One name exposed somewhere in the network, and the node that exposes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// The name.
    pub name: SocketName,
    /// The `<PORT>` of the TCP address it is exposed at, `tcp:<HOST>:<PORT>`, on the node listed
    /// for it: see [who has a name](self#who-has-a-name). `None` when that node exposes it at a
    /// Unix socket's path, whatever the path holds, and when only members on noos 0.1.37 or
    /// earlier, which give no ports, expose it. Members learn the port, never the host or path.
    pub port: Option<u16>,
    /// The node that exposes it, this node or a member: see [who has a name](self#who-has-a-name).
    /// Only when members on noos 0.1.37 or earlier alone expose it, each of them, ordered by node
    /// ID.
    pub nodes: Vec<NodeId>,
}

/// The ALPN members give each other their names on.
pub(crate) const SERVICES_ALPN: &[u8] = b"noos/services/1";

/// How often a node looks for members it hasn't given its current names to, when nothing wakes
/// it sooner.
const TICK: Duration = Duration::from_secs(1);

/// How long a node waits before dialling again a member it couldn't exchange names with.
const RETRY: Duration = Duration::from_secs(2);

/// How long one exchange may take, the dial included: what a member that isn't there costs.
const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

/// Why a node closed a services connection: the dialler is not a member of its network.
const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// The reason sent with [`CLOSE_NOT_MEMBER`].
const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// Why a node hung up on an exchange: it is over.
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// The shape of [`Config::services_path`](crate::Config::services_path).
const FILE_VERSION: u32 = 1;

/// What follows a [`ServicesMessage`] in its frame: the newest [`Event`] the sender knows for each
/// name, its own included, ordered by name. See [the protocol](self#the-protocol).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Times {
    events: Vec<EventWire>,
}

/// An [`Event`] as [`Times`] carries it.
#[derive(Debug, Serialize, Deserialize)]
struct EventWire {
    name: String,
    at: u64,
    node: [u8; 32],
    exposed: bool,
    /// The `<PORT>` of the TCP address exposed, when the name is exposed at one: never the host
    /// or a Unix socket's path.
    port: Option<u16>,
}

/// The newest thing a node knows happened to a name: `node` exposed it, or unexposed it, `at`
/// milliseconds since the Unix epoch by its clock, with the port of the TCP address it exposed it
/// at, when it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Event {
    at: u64,
    node: NodeId,
    exposed: bool,
    port: Option<u16>,
}

impl Event {
    /// What orders events: the later by the clock, then the greater node ID.
    fn key(&self) -> (u64, NodeId) {
        (self.at, self.node)
    }
}

/// Keep `event` for `name` in `events` when it is newer than the one there. `true` when it was.
fn keep_newer(events: &mut BTreeMap<SocketName, Event>, name: SocketName, event: Event) -> bool {
    match events.get(&name) {
        Some(kept) if kept.key() >= event.key() => false,
        _ => {
            events.insert(name, event);
            true
        }
    }
}

/// A message on `noos/services/1`.
#[derive(Debug, Serialize, Deserialize)]
enum ServicesMessage {
    /// What the dialler sends: the network it claims to be a member of, and its names.
    Names {
        network: [u8; NetworkId::LEN],
        names: Vec<String>,
    },
    /// The answerer's names, once it has kept the dialler's.
    Answer { names: Vec<String> },
}

/// This node's names, which [`ExposedStore`] holds, and what each member last gave it.
#[derive(Debug)]
pub(crate) struct ServicesStore {
    /// `<data_dir>/services.json`.
    path: PathBuf,
    exposed: Arc<ExposedStore>,
    /// This node.
    this: NodeId,
    /// Whether this node gives and takes [`Times`]: `false` only to stand in for a node on noos
    /// 0.1.37 or earlier, as [`Config::share_exposure_times`](crate::Config) asks.
    times: bool,
    kept: Mutex<Kept>,
    /// Woken when this node's names change, so they are given straight away.
    changed: Notify,
}

#[derive(Debug, Default)]
struct Kept {
    /// What each member gave, under the join it was a member by then.
    received: BTreeMap<NodeId, Received>,
    /// The newest event this node heard of for each name, from any member, about any node but
    /// this one: this node's own are in its [`ExposedStore`].
    events: BTreeMap<SocketName, Event>,
    /// Which of this node's names each member was given in this run, as the generation they
    /// were, under the join it was a member by. Not saved: a node that starts again has given
    /// nobody anything.
    given: HashMap<(NodeId, Change), u64>,
    /// Counts the changes to this node's names in this run.
    generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Received {
    join: Change,
    names: BTreeSet<SocketName>,
    /// Whether the member gave [`Times`]: `false` for a member on noos 0.1.37 or earlier.
    stamped: bool,
}

/// The file.
///
/// `events`, and each member's `stamped`, are newer than the rest, and are none and `false` in a
/// file an older release wrote: its members count as giving no times until they give their names
/// again.
#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    members: Vec<StoredMember>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    events: Vec<StoredEvent>,
}

/// One member's names as the file holds them.
#[derive(Serialize, Deserialize)]
struct StoredMember {
    id: EndpointId,
    /// The join they were received under.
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
    /// What `path` kept of the members' names, with this node's own read from `exposed`.
    ///
    /// A file this build can't read is a node that has kept nothing: it says nothing about whom
    /// to trust, and every member gives its names again the next time the two meet.
    ///
    /// `this` is this node, and `times` whether it gives and takes [`Times`].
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

    /// Note that this node's names changed, so every member is given them again.
    pub(crate) fn changed(&self) {
        self.lock().generation += 1;
        self.changed.notify_one();
    }

    /// This node's names, ordered, with the newest event this node knows for each name in
    /// `network`, and the generation they are at least as new as.
    ///
    /// The generation is read first: names that changed in between are given again.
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

    /// The newest event this node knows for each name: its own, and those it heard about the
    /// members `network` lists now. None when it stands in for a node that gives no times.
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

    /// Every name exposed in `network` and by this node, ordered by name, each with the node
    /// that has it and the port it is at there: see [who has a name](self#who-has-a-name).
    pub(crate) fn report(&self, network: &NetworkStore) -> Vec<Service> {
        let mut services: BTreeMap<SocketName, (Option<u16>, Vec<NodeId>)> = BTreeMap::new();
        for (name, event) in self.view(network) {
            if event.exposed {
                services.insert(name, (event.port, vec![event.node]));
            }
        }

        // Names only nodes on noos 0.1.37 or earlier expose, each with all of them, as that
        // release lists them.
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

    /// Give up each name this node exposes that this node knows a node in `network` exposed or
    /// unexposed later, and give the members this node's names again when it gave one up.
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

    /// Keep `names`, which `node` gave while a member by `join`, and the events in `times` that
    /// are newer than the ones this node knows. Text that isn't a name is left out, and so are
    /// events about this node, which knows its own.
    fn receive(&self, node: NodeId, join: Change, names: Vec<String>, times: Option<Times>) {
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
        for event in times.map(|times| times.events).unwrap_or_default() {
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

    /// Whether `node`, a member by `join`, has been given this node's names at `generation`.
    fn given(&self, node: NodeId, join: Change, generation: u64) -> bool {
        self.lock().given.get(&(node, join)) == Some(&generation)
    }

    fn mark_given(&self, node: NodeId, join: Change, generation: u64) {
        let mut kept = self.lock();
        let given = kept.given.entry((node, join)).or_default();
        *given = (*given).max(generation);
    }

    /// Forget everything kept for a node that is not one of `members` by the join it is kept
    /// under: a member that left or was removed, or left and joined again.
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

    /// Forget every member's names and events, and everything given: what leaving does.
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

    /// Write what is kept, best effort: a node that can't write it keeps it in memory, and only
    /// a restart loses it.
    fn save(&self, kept: &Kept) {
        let _ = write_file(&self.path, &kept.received, &kept.events);
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("services store lock")
    }
}

/// `noos/services/1`, both ways: it answers members that give this node their names, and it is
/// what gives this node's names to its members.
#[derive(Debug, Clone)]
pub(crate) struct ServicesHandler {
    network: Arc<NetworkStore>,
    services: Arc<ServicesStore>,
    endpoint: Endpoint,
    /// The members `endpoint` has dialled: see [`key_exchange::connect`].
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

    /// Exchange names with every member that hasn't been given this node's current ones, for as
    /// long as this node runs: see [when it happens](self#when-it-happens).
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

            // An exchange that ends is seen at the next tick, and a change to this node's names
            // straight away.
            tokio::select! {
                () = tokio::time::sleep(TICK) => (),
                () = self.services.changed.notified() => (),
            }
        }
    }

    /// Dial `member`, a member by `join`, and exchange names with it. `None` when that didn't
    /// finish.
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

    /// The dialler's half of [the protocol](self#the-protocol).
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

        // Still a member, by the same join, now that it has answered: what it gave is kept under
        // that join.
        if self.network.membership(node) != Some(join) {
            return None;
        }
        self.services.receive(node, join, names, times);
        self.services.mark_given(node, join, generation);
        self.services.settle(&self.network);

        Some(())
    }

    /// Send `message`, with `times` after it unless this node stands in for one that gives none.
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

    /// The answerer's half of [the protocol](self#the-protocol).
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
        self.services.receive(remote, join, names, times);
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

        // Held until the dialler hangs up, which it does once it has the answer: closing first
        // is how an answer that was sent turns into one that never arrived.
        let _ = timeout(EXCHANGE_LIMIT, connection.closed()).await;

        Ok(())
    }
}

/// What the file at `path` keeps, or `None` when there is no file or it can't be read.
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

/// Save `received` and `events` to `path` the way the network record is saved: a private temp
/// file, synced, renamed over the old one. Nothing kept is no file at all.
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

/// The file a half-finished write leaves behind.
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

    /// What a member gave is kept across a reopen, names only, and text that isn't a name is
    /// left out.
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
            vec!["web".to_owned(), "Not A Name".to_owned(), "db".to_owned()],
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
                    // About this node, which knows its own: left out.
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
