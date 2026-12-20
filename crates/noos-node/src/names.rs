//! A node's name, and how the members of a network give each other theirs.
//!
//! # The problem
//!
//! A node's name is what commands take in place of its 64-character node ID, and only its own
//! network knows the names of its members: every member has to give the others its name, and a
//! node has to keep what it was given, so `noos net` can end its rows with the names and a
//! command can take one in place of an ID.
//!
//! # Who gives what to whom
//!
//! A node gives its name only to the nodes its record lists as members, by dialling them, and
//! takes a member's only from a node its record lists, on a connection that claims its own
//! network. A name travels as text and reads back as a [`NodeName`], so text that isn't a name is
//! left out.
//!
//! # The protocol
//!
//! `noos/names/1`, apart from the other protocols so that a node on noos 0.1.33 or earlier, which
//! doesn't speak it, simply refuses the dial and nothing else changes for it:
//!
//! ```text
//! dialler                                answerer
//! Names { network, name }          ->    keeps it, the dialler being a member, then
//!                                  <-    Answer { name }
//! ```
//!
//! An answerer that doesn't take it closes the connection with a reason, and sends nothing.
//!
//! # When it happens
//!
//! A node gives its name to each member it hasn't given its current name to, under that member's
//! current join. One exchange covers both directions. So:
//!
//! - a node that starts has given nobody its name, and dials every member;
//! - a node whose name is set or cleared with `noos name` dials every member at once, well within
//!   the 10 seconds a member has to see the change;
//! - a member that joins again has a new join, and is dialled again;
//! - a member that can't be reached is tried again every [`RETRY`], every [`TICK`] at most.
//!
//! # What is kept
//!
//! This node's own name lives in [`Config::name_path`](crate::Config::name_path), set or cleared
//! by its owner and kept across restarts. What each member gave is kept in memory under the join
//! it gave it in, listed only while that member is a member by that same join: a member that
//! leaves or is removed is forgotten, and one that joins again gives its name again. Leaving
//! forgets every member's.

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

/// The ALPN members give each other their names on.
pub(crate) const NAMES_ALPN: &[u8] = b"noos/names/1";

/// How often a node looks for members it hasn't given its current name to, when nothing wakes it
/// sooner.
const TICK: Duration = Duration::from_secs(1);

/// How long a node waits before dialling again a member it couldn't exchange a name with.
const RETRY: Duration = Duration::from_secs(2);

/// How long one exchange may take, the dial included: what a member that isn't there costs.
const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

/// Why a node closed a names connection: the dialler is not a member of its network.
const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// The reason sent with [`CLOSE_NOT_MEMBER`].
const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// Why a node hung up on an exchange: it is over.
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// The shape of [`Config::name_path`](crate::Config::name_path).
const FILE_VERSION: u32 = 1;

/// A message on `noos/names/1`.
#[derive(Debug, Serialize, Deserialize)]
enum NamesMessage {
    /// What the dialler sends: the network it claims to be a member of, and its name.
    Names {
        network: [u8; NetworkId::LEN],
        name: Option<String>,
    },
    /// The answerer's name, once it has kept the dialler's.
    Answer { name: Option<String> },
}

/// This node's name, which its owner set or cleared or that its hostname gave it, and what each
/// member last gave.
#[derive(Debug)]
pub(crate) struct NamesStore {
    /// `<data_dir>/name.json`: this node's own name, or the mark that its owner cleared it.
    path: PathBuf,
    kept: Mutex<Kept>,
    /// Woken when this node's name is set or cleared, so every member is given it again.
    changed: Notify,
}

#[derive(Debug, Default)]
struct Kept {
    /// This node's name, or `None` when it has none.
    own: Option<NodeName>,
    /// What each member gave, under the join it was a member by then.
    received: BTreeMap<NodeId, Received>,
    /// Which of this node's names each member was given in this run, as the generation they
    /// were, under the join it was a member by. Not saved: a node that starts again has given
    /// nobody anything.
    given: HashMap<(NodeId, Change), u64>,
    /// Counts the changes to this node's name in this run.
    generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Received {
    join: Change,
    name: Option<NodeName>,
}

/// The file holding this node's own name.
#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    name: Option<String>,
}

impl NamesStore {
    /// The store for a node whose hostname is `hostname`: its own name from the file at `path`
    /// when its owner set or cleared one, and from the hostname when they didn't.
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

    /// Give this node `name`, or clear its name with `None`, and note the change so every member
    /// is given it again.
    pub(crate) fn set(&self, name: Option<NodeName>) -> Result<()> {
        write_file(&self.path, name.as_ref())?;

        let mut kept = self.lock();
        kept.own = name;
        kept.generation += 1;
        drop(kept);
        self.changed.notify_waiters();

        Ok(())
    }

    /// This node's name and the generation they are at least as new as.
    ///
    /// The generation is read first: names that changed in between are given again.
    pub(crate) fn current(&self) -> (u64, Option<NodeName>) {
        let kept = self.lock();
        (kept.generation, kept.own.clone())
    }

    pub(crate) fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Every name this node's network has: this node's own, and each member's as it last gave
    /// it by its current join, ordered by node ID. A node with no name is left out.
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

    /// Keep `name`, which `node` gave while a member by `join`.
    fn receive(&self, node: NodeId, join: Change, name: Option<&str>) {
        let name = name.and_then(|name| name.parse().ok());
        let received = Received { join, name };

        let mut kept = self.lock();
        kept.received.insert(node, received);
    }

    /// Whether `node`, a member by `join`, has been given this node's name at `generation`.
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
        kept.received
            .retain(|node, received| members.get(node) == Some(&received.join));
        kept.given
            .retain(|(node, join), _| members.get(node) == Some(join));
    }

    /// Forget every member's name: what leaving does. This node's own name stays.
    pub(crate) fn forget_received(&self) {
        self.lock().received.clear();
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("names store lock")
    }
}

/// `noos/names/1`, both ways: it answers members that give this node their names, and it is what
/// gives this node's name to its members.
#[derive(Debug, Clone)]
pub(crate) struct NamesHandler {
    network: Arc<NetworkStore>,
    names: Arc<NamesStore>,
    endpoint: Endpoint,
    /// The members `endpoint` has dialled: see [`key_exchange::connect`].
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

    /// Exchange names with every member that hasn't been given this node's current one, for as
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

            // An exchange that ends is seen at the next tick, and a change to this node's name
            // straight away.
            tokio::select! {
                () = tokio::time::sleep(TICK) => (),
                () = self.names.changed.notified() => (),
            }
        }
    }

    /// Dial `member`, a member by `join`, and exchange names with it. `None` when that didn't
    /// finish.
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

    /// The dialler's half of [the protocol](self#the-protocol).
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

        // Still a member, by the same join, now that it has answered: what it gave is kept under
        // that join.
        if self.network.membership(node) != Some(join) {
            return None;
        }
        self.names.receive(node, join, name.as_deref());
        self.names.mark_given(node, join, generation);

        Some(())
    }

    /// The answerer's half of [the protocol](self#the-protocol).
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

        // Held until the dialler hangs up, which it does once it has the answer: closing first
        // is how an answer that was sent turns into one that never arrived.
        let _ = timeout(EXCHANGE_LIMIT, connection.closed()).await;

        Ok(())
    }
}

/// The machine's hostname, as the system reports it: `/proc/sys/kernel/hostname` on Linux, and
/// the `hostname` command elsewhere. `None` when nothing reports one.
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

/// What the file at `path` holds, or `None` when there is no file or it can't be read.
fn read_file(path: &Path) -> Option<StoredFile> {
    let text = std::fs::read_to_string(path).ok()?;
    let stored: StoredFile = serde_json::from_str(&text).ok()?;
    (stored.version == FILE_VERSION).then_some(stored)
}

/// Save this node's name to `path` the way the other files are saved: a private temp file,
/// synced, renamed over the old one. A cleared name is the file with no name in it, so the
/// hostname doesn't come back.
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

/// The file a half-finished write leaves behind.
fn temp_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}
