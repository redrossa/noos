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
//! names no node, so a member can't pass on what a third gave it. A node gives its names only to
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
//! After each message, in the same frame, a node on this release adds when it exposed each of its
//! names, in the order of the names, and when it unexposed each name it gave up: [`Times`]. A node
//! on noos 0.1.37 or earlier reads the message and leaves the rest of the frame unread, and sends
//! nothing after its own, which is how a node knows a member is on such a release.
//!
//! # Who has a name
//!
//! A name is exposed on one node at a time: the one that exposed it last, by the clock of the
//! node that exposed it, and of two at the same time, the greater node ID. So exposing a name a
//! member exposes takes it over, and that member, once it hears of it, stops exposing it (see
//! [`ExposedStore::give_up`]). A name unexposed later than another node exposed it is given up
//! there too, so the node it was taken from doesn't get it back. What each node hears, it hears
//! from the node that exposed or unexposed the name, as with the names themselves.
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

/// What follows a [`ServicesMessage`] in its frame: when the sender exposed each of the names in
/// the message, in their order, and when it unexposed each name it gave up, in milliseconds since
/// the Unix epoch by its clock. See [the protocol](self#the-protocol).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Times {
    exposed: Vec<u64>,
    unexposed: Vec<(String, u64)>,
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
    /// When the member exposed and unexposed its names, or `None` for a member on noos 0.1.37
    /// or earlier, which gives no times.
    times: Option<ReceivedTimes>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReceivedTimes {
    exposed: BTreeMap<SocketName, u64>,
    unexposed: BTreeMap<SocketName, u64>,
}

impl ReceivedTimes {
    /// The times `names` and `times` give, or `None` when they don't match up: a time for each
    /// name. Text that isn't a name is left out with its time.
    fn read(names: &[String], times: Times) -> Option<ReceivedTimes> {
        if times.exposed.len() != names.len() {
            return None;
        }
        let exposed = names
            .iter()
            .zip(times.exposed)
            .filter_map(|(name, at)| Some((name.parse().ok()?, at)))
            .collect();
        let unexposed = times
            .unexposed
            .into_iter()
            .filter_map(|(name, at)| Some((name.parse().ok()?, at)))
            .collect();
        Some(ReceivedTimes { exposed, unexposed })
    }
}

/// The file.
#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    members: Vec<StoredMember>,
}

/// One member's names as the file holds them.
///
/// `times` is new beside the names, and is none in a file an older release wrote: its members
/// count as giving no times until they give their names again.
#[derive(Serialize, Deserialize)]
struct StoredMember {
    id: EndpointId,
    /// The join they were received under.
    join: StoredJoin,
    names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    times: Option<StoredTimes>,
}

#[derive(Serialize, Deserialize)]
struct StoredTimes {
    exposed: Vec<(String, u64)>,
    unexposed: Vec<(String, u64)>,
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
        let received = read_file(&path).unwrap_or_default();

        ServicesStore {
            path,
            exposed,
            this,
            times,
            kept: Mutex::new(Kept {
                received,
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

    /// This node's names, ordered, with when they were exposed and unexposed, and the generation
    /// they are at least as new as.
    ///
    /// The generation is read first: names that changed in between are given again.
    fn own(&self) -> (u64, Vec<String>, Times) {
        let generation = self.lock().generation;
        let (exposed, unexposed) = self.exposed.times();
        let names = exposed.iter().map(|(name, _)| name.to_string()).collect();
        let times = Times {
            exposed: exposed.iter().map(|(_, at)| *at).collect(),
            unexposed: unexposed
                .iter()
                .map(|(name, at)| (name.to_string(), *at))
                .collect(),
        };
        (generation, names, times)
    }

    fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Every name exposed in `network` and by this node, ordered by name, each with the node
    /// that has it: see [who has a name](self#who-has-a-name). The names are this node's own and
    /// the ones each member gave by its current join.
    pub(crate) fn report(&self, network: &NetworkStore) -> Vec<Service> {
        let claims = self.claims(network);

        claims
            .into_iter()
            .filter_map(|(name, claim)| {
                let nodes = match claim.holder() {
                    Some(node) => vec![node],
                    None if !claim.older.is_empty() => claim.older.into_iter().collect(),
                    None => return None,
                };
                Some(Service { name, nodes })
            })
            .collect()
    }

    /// What this node knows of each name, from itself and from the members by their current
    /// joins in `network`.
    fn claims(&self, network: &NetworkStore) -> BTreeMap<SocketName, Claim> {
        let mut claims: BTreeMap<SocketName, Claim> = BTreeMap::new();
        let (exposed, unexposed) = self.exposed.times();
        for (name, at) in exposed {
            let claim = claims.entry(name).or_default();
            if self.times {
                claim.exposed.push((at, self.this));
            } else {
                claim.older.insert(self.this);
            }
        }
        if self.times {
            for (name, at) in unexposed {
                claims.entry(name).or_default().unexposed((at, self.this));
            }
        }

        let kept = self.lock();
        for (addr, join) in network.members_with_joins() {
            let node = NodeId::from(addr.id);
            let Some(received) = kept.received.get(&node).filter(|got| got.join == join) else {
                continue;
            };
            match received.times.as_ref().filter(|_| self.times) {
                Some(times) => {
                    for (name, at) in &times.exposed {
                        claims
                            .entry(name.clone())
                            .or_default()
                            .exposed
                            .push((*at, node));
                    }
                    for (name, at) in &times.unexposed {
                        claims
                            .entry(name.clone())
                            .or_default()
                            .unexposed((*at, node));
                    }
                }
                None => {
                    for name in &received.names {
                        claims.entry(name.clone()).or_default().older.insert(node);
                    }
                }
            }
        }

        claims
    }

    /// Give up each name this node exposes that a member in `network` exposed or unexposed later,
    /// as it last told this node, and give the members this node's names again when it gave one
    /// up.
    pub(crate) fn settle(&self, network: &NetworkStore) {
        if !self.times {
            return;
        }

        let (exposed, _) = self.exposed.times();
        let claims = self.claims(network);
        let mut gave_up = false;
        for (name, at) in exposed {
            let beaten = claims
                .get(&name)
                .is_some_and(|claim| claim.holder() != Some(self.this));
            if beaten && self.exposed.give_up(&name, at).unwrap_or(false) {
                gave_up = true;
            }
        }
        if gave_up {
            self.changed();
        }
    }

    /// Keep `names`, which `node` gave while a member by `join`, with `times` when it gave them.
    /// Text that isn't a name is left out.
    fn receive(&self, node: NodeId, join: Change, names: Vec<String>, times: Option<Times>) {
        let times = times
            .filter(|_| self.times)
            .and_then(|times| ReceivedTimes::read(&names, times));
        let names = names.iter().filter_map(|name| name.parse().ok()).collect();
        let received = Received { join, names, times };

        let mut kept = self.lock();
        if kept.received.get(&node) == Some(&received) {
            return;
        }
        kept.received.insert(node, received);
        self.save(&kept);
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

    /// Forget every member's names, and everything given: what leaving does.
    pub(crate) fn forget_all(&self) {
        let mut kept = self.lock();
        kept.given.clear();
        if kept.received.is_empty() {
            return;
        }
        kept.received.clear();
        self.save(&kept);
    }

    /// Write what is kept, best effort: a node that can't write it keeps it in memory, and only
    /// a restart loses it.
    fn save(&self, kept: &Kept) {
        let _ = write_file(&self.path, &kept.received);
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("services store lock")
    }
}

/// What a node knows of one name.
#[derive(Debug, Default)]
struct Claim {
    /// Each node on this release that exposes it, with when it exposed it.
    exposed: Vec<(u64, NodeId)>,
    /// The latest a node on this release unexposed it, with that node.
    gone: Option<(u64, NodeId)>,
    /// Each node on noos 0.1.37 or earlier that exposes it.
    older: BTreeSet<NodeId>,
}

impl Claim {
    fn unexposed(&mut self, at: (u64, NodeId)) {
        self.gone = self.gone.max(Some(at));
    }

    /// The node on this release that has the name: the one that exposed it last, by its clock,
    /// then by node ID, unless it was unexposed later than that.
    fn holder(&self) -> Option<NodeId> {
        let last = self.exposed.iter().max()?;
        if self.gone.is_some_and(|gone| gone > *last) {
            return None;
        }
        Some(last.1)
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
        let (generation, names, times) = self.services.own();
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

        let (generation, names, times) = self.services.own();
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
                let names = member
                    .names
                    .iter()
                    .filter_map(|name| name.parse().ok())
                    .collect();
                let times = member.times.map(|times| {
                    let read = |pairs: Vec<(String, u64)>| {
                        pairs
                            .into_iter()
                            .filter_map(|(name, at)| Some((name.parse().ok()?, at)))
                            .collect()
                    };
                    ReceivedTimes {
                        exposed: read(times.exposed),
                        unexposed: read(times.unexposed),
                    }
                });
                (NodeId::from(member.id), Received { join, names, times })
            })
            .collect(),
    )
}

/// Save `received` to `path` the way the network record is saved: a private temp file, synced,
/// renamed over the old one. Nothing kept is no file at all.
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
                names: received.names.iter().map(SocketName::to_string).collect(),
                times: received.times.as_ref().map(|times| {
                    let write = |pairs: &BTreeMap<SocketName, u64>| {
                        pairs
                            .iter()
                            .map(|(name, at)| (name.to_string(), *at))
                            .collect()
                    };
                    StoredTimes {
                        exposed: write(&times.exposed),
                        unexposed: write(&times.unexposed),
                    }
                }),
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
                exposed: vec![3, 2, 1],
                unexposed: vec![("old".to_owned(), 4)],
            }),
        );

        let reopened = ServicesStore::open(path, exposed, this, true);
        let kept = reopened.lock().received.get(&member).cloned();
        let kept = kept.expect("the member's names are kept");
        let names: Vec<String> = kept.names.iter().map(SocketName::to_string).collect();
        assert_eq!(names, ["db", "web"]);
        let times = kept.times.expect("and when they were exposed");
        let text = |pairs: &BTreeMap<SocketName, u64>| -> Vec<(String, u64)> {
            pairs
                .iter()
                .map(|(name, at)| (name.to_string(), *at))
                .collect()
        };
        assert_eq!(
            text(&times.exposed),
            [("db".to_owned(), 1), ("web".to_owned(), 3)]
        );
        assert_eq!(text(&times.unexposed), [("old".to_owned(), 4)]);
    }
}
