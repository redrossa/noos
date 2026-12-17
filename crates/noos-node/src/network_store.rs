//! The node's network record: what it is in, who is in it with it, how each of them was
//! last reached, and this node's counter.
//!
//! [`NetworkStore`] is the only thing that reads or writes
//! [`Config::network_path`](crate::Config::network_path). It keeps the record in memory
//! behind a lock, which is what the local socket answers come from, and writes the file
//! after every change, so the file is never behind the memory and a restart picks up
//! where the last run left off.
//!
//! What the entries and stamps mean, and how two records merge, is in
//! [`membership`](crate::membership).
//!
//! # The file
//!
//! JSON, so a person can read their own node's state:
//!
//! ```json
//! {
//!   "version": 2,
//!   "counter": 5,
//!   "network": "6b1ce0a2f3d40785c9e1b6a5d4c3b2a1",
//!   "nodes": [
//!     {
//!       "id": "ae58ff88…02b6",
//!       "addr": { "stamp": 4, "addrs": [{ "Ip": "10.0.0.2:44300" }] },
//!       "change": { "status": "joined", "stamp": 4, "by": "5f0c…91aa" }
//!     }
//!   ],
//!   "removed": ["9a1b…77c0"]
//! }
//! ```
//!
//! - **`version`** is the shape of the file, not of the network. A record of a version
//!   this build does not understand is reported, never half-read. Version 1 had no stamps
//!   and no removal markers; it is refused rather than upgraded.
//! - **`counter`** is this node's counter: the highest stamp it has given or heard of. It
//!   is kept even when the node is in no network, because a node that left and joins
//!   again must stamp its changes above its own earlier leave.
//! - **`network`** is this node's [`NetworkId`], or `null` for no network.
//! - **`nodes`** holds one entry per other node this network has had: its node ID, the
//!   addresses it was last known on with the stamp they were learned at, and its latest
//!   join or leave. A node that left stays here as a removal marker, and is not a member.
//!   The addresses are stored because there is often no way to look one up. In
//!   [`NetworkMode::LocalOnly`](crate::NetworkMode::LocalOnly) a member is only
//!   dialable on an address a member was told about.
//!
//! - **`removed`** holds every node removed from the network that this node knows of, and is
//!   left out when there is none: see [removals](#removals).
//!
//! A node that has never been in a network writes no file at all, so the file's absence
//! means **no network and a counter of 0**. Mode `0600`, like the secret key: the record
//! names who this node trusts.
//!
//! # Removals
//!
//! A removal is permanent for a node ID, so it is not a change with a stamp that a later join
//! could beat: it is a set of node IDs beside the entries, and a node in it is not a member,
//! whatever its entry says. The set only grows, so two sets merge by union, in any order.
//!
//! The entries are left as they are. That is what lets a removal beat a member on noos 0.1.9,
//! which doesn't know of removals: its record still lists the removed node as joined, and a
//! sync with it merges that entry as before, while the removal keeps the node out.
//!
//! The field was added to version 2 rather than making a version 3: an older build ignores a
//! field it doesn't know, so a record with removals is still one it reads, and it then holds
//! no removals, as a node on that build should.
//!
//! # Who else hears of a change
//!
//! Some things a node keeps belong to the members of its network and go with them, such as the
//! members it lets run commands on it: see [`accept_runs`](crate::accept_runs). Whoever keeps one
//! registers with [`NetworkStore::on_members_changed`], and hears the members there are after
//! every change, under the record's lock, so no change to the members is missed in between.
//!
//! # Writing it
//!
//! A change is written to `<network.json>.tmp`, synced, then renamed over the record, and
//! the directory is synced so the rename itself survives a crash. A reader therefore sees
//! either the whole old record or the whole new one, never half of either. A
//! `.tmp` left by a run that was killed part-way is not a record: it is removed when the
//! record is opened next, before anything reads it.
//!
//! [`EndpointAddr`]: iroh::EndpointAddr

use std::{
    collections::BTreeSet,
    fmt,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use iroh::{EndpointAddr, EndpointId, TransportAddr};
use serde::{Deserialize, Serialize};

use crate::{
    Error, Member, Network, NetworkId, NodeId, Result, fs,
    membership::{self, Addr, Change, Entry, Stamp, Status},
};

/// The record shape this build reads and writes.
///
/// Bump it when [`StoredRecord`] changes shape, so an older or newer file is refused by
/// name rather than misread. A field an older build can ignore, like `removed`, is not a new
/// shape.
const RECORD_VERSION: u32 = 2;

/// The node's network record, in memory and on disk.
#[derive(Debug)]
pub(crate) struct NetworkStore {
    /// `<data_dir>/network.json`: where the record is saved.
    path: PathBuf,
    /// This node, which is who the changes it makes itself are recorded by.
    this_node: NodeId,
    /// The record every request reports and every change updates.
    ///
    /// The lock is held for the whole of a change, including its write, which is a short
    /// local file write. It is never held across an `await`.
    state: Mutex<NetworkState>,
    /// The address this node last advertised in a sync, in this run: see
    /// [`advertise`](Self::advertise). Not saved, so a restarted node's first sync always
    /// counts as a new address.
    advertised: Mutex<Option<EndpointAddr>>,
    /// Whether a join this node made is in flight: see [`start_join`](Self::start_join).
    /// Only ever locked while `state` is.
    joining: Mutex<bool>,
    /// Who hears the members after every change: see [`on_members_changed`](Self::on_members_changed).
    members_changed: OnceLock<MembersChanged>,
    /// Whether this node is leaving: its record without the network is saved, while it tells the
    /// members from the record it still holds. Changes then stay in memory, so none saves the
    /// network again: see [`commit_leave`](Self::commit_leave). Only ever changed while `state`
    /// is locked.
    leaving: AtomicBool,
    /// How the next saves of a leave fail, as a test asks: see
    /// [`fail_next_saves`](Self::fail_next_saves).
    #[cfg(test)]
    faults: Mutex<std::collections::VecDeque<Fault>>,
}

/// How a save a test asks to fail fails: see [`NetworkStore::fail_next_saves`].
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
    /// Writing the new record fails partway, before it replaced the old one, as on a full disk.
    BeforeReplacing,
    /// As [`BeforeReplacing`](Self::BeforeReplacing), and removing the part written fails too.
    TempStays,
    /// After the new record replaced the old one, as when syncing the folder fails.
    AfterReplacing,
}

/// What [`NetworkStore::commit_leave`] saved.
#[derive(Debug)]
pub(crate) enum LeaveSaved {
    /// Nothing: this node is in no network.
    NotInNetwork,
    /// The record without the network.
    Saved {
        /// This node's leave, recorded by this node.
        left: Change,
        /// The addresses of the members to tell.
        members: Vec<EndpointAddr>,
        /// The error saving the record gave after it replaced the old one, and how putting the
        /// old one back failed, should both have failed: the record is saved without the network
        /// all the same.
        unrestored: Option<Box<(Error, Failed)>>,
    },
}

/// A step that failed, `err`, and what it, or undoing what came before it, left behind: a line
/// for each, saying what is left and how to recover. None when nothing changed.
#[derive(Debug)]
pub(crate) struct Failed {
    pub(crate) err: Error,
    pub(crate) leftovers: Vec<String>,
}

impl Failed {
    /// `err`, which left nothing behind.
    pub(crate) fn new(err: impl Into<Error>) -> Self {
        Failed {
            err: err.into(),
            leftovers: Vec::new(),
        }
    }

    /// Note that removing `path`, which this step made, failed with `err`.
    pub(crate) fn not_removed(&mut self, path: &Path, err: Error) {
        self.leftovers.push(format!(
            "could not remove {}: {err}; remove it",
            path.display()
        ));
    }
}

/// A save that failed: before the new record replaced the old one, so the old one is still
/// there, or after, so the new one is.
#[derive(Debug)]
pub(crate) enum Unsaved {
    Before(Failed),
    After(Error),
}

impl Unsaved {
    fn into_error(self) -> Error {
        match self {
            Unsaved::Before(failed) => failed.err,
            Unsaved::After(err) => err,
        }
    }
}

/// Something that hears the members there are: see [`NetworkStore::on_members_changed`].
type HearMembers = dyn Fn(&BTreeSet<NodeId>) + Send + Sync;

/// What [`NetworkStore::on_members_changed`] calls.
struct MembersChanged(Box<HearMembers>);

impl fmt::Debug for MembersChanged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MembersChanged")
    }
}

/// A join this node has started, from [`NetworkStore::start_join`]. Dropping it ends the
/// join, however it ended.
pub(crate) struct JoinInFlight<'a> {
    store: &'a NetworkStore,
    /// This node's counter as the join started: what the offer carries.
    pub(crate) counter: Stamp,
}

impl Drop for JoinInFlight<'_> {
    fn drop(&mut self) {
        let _state = self.store.lock();
        *self.store.joining() = false;
    }
}

/// The in-memory record: the counter, which network, every other node it has had, and the
/// nodes removed from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NetworkState {
    /// This node's counter. It only goes up, and it is never below a stamp in `entries`.
    counter: Stamp,
    /// The network this node is in, or `None` for none.
    network: Option<NetworkId>,
    /// Every other node of the network, members and removal markers, sorted by node ID.
    entries: Vec<Entry>,
    /// Every node removed from the network that this node knows of: see [removals](self#removals).
    removed: BTreeSet<NodeId>,
}

impl NetworkState {
    /// The record of a node that has never been in a network.
    fn empty() -> Self {
        Self {
            counter: 0,
            network: None,
            entries: Vec::new(),
            removed: BTreeSet::new(),
        }
    }

    /// The next value of the counter, for a change this node is making now.
    fn tick(&mut self) -> Stamp {
        // Saturating, because another node's counter is what this one moves past, and a
        // node that sent the largest counter there is must not make this one panic.
        self.counter = self.counter.saturating_add(1);
        self.counter
    }

    /// Merge `theirs` into this record by the merge rule, and move the counter past every
    /// stamp in it.
    fn absorb(&mut self, theirs: &[Entry]) {
        self.entries = membership::merge(&self.entries, theirs);
        let newest = theirs.iter().map(Entry::newest_stamp).max().unwrap_or(0);
        self.counter = self.counter.max(newest);
    }

    /// Merge what another node told this one: `theirs`, from the record of a node whose
    /// counter was at least `counter`.
    ///
    /// The counter moves past everything heard, entries about this node included. Those
    /// entries are then dropped, because a record holds the *other* nodes: whatever
    /// another node says about this one, this node is the one that knows.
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

    /// The entries that are members: neither removal markers nor nodes removed from the
    /// network.
    fn members(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .filter(|entry| entry.is_member() && !self.removed.contains(&entry.node))
    }

    /// The entry for `node`, if it is a member.
    fn member(&self, node: NodeId) -> Option<&Entry> {
        self.members().find(|entry| entry.node == node)
    }

    /// Every member's node ID: none in no network.
    fn member_ids(&self) -> BTreeSet<NodeId> {
        if self.network.is_none() {
            return BTreeSet::new();
        }
        self.members().map(|entry| entry.node).collect()
    }
}

/// How a node answers a hello: see [`NetworkStore::greet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Greeting {
    /// Same network, and the dialler is a member: a sync follows.
    Welcome {
        /// This node's network, which is the one claimed.
        network: NetworkId,
        /// This node's counter.
        counter: Stamp,
    },
    /// This node is not in the claimed network, as of this stamp.
    NotInNetwork {
        /// A fresh stamp from this node's counter, which the dialler records its leave at.
        counter: Stamp,
    },
    /// Same network, and the dialler is not a member.
    NotMember,
    /// Not in the claimed network, and part-way through a join, so not saying anything
    /// stamped: see [`NetworkStore::start_join`].
    Joining,
}

/// What asking to remove a node came to: see [`NetworkStore::remove`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removal {
    /// The node is removed from this node's network from now on.
    Removed,
    /// This node is in no network, so there is nobody to remove.
    NotInNetwork,
    /// The node is this node, which leaves rather than being removed.
    Itself,
    /// This node doesn't list the node as a member: it never was one, it left, or it was
    /// removed already.
    NotMember,
}

/// What admitting a joiner produced: what the joiner is answered with, and who to tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Admitted {
    /// The network the joiner is in now.
    pub(crate) network: NetworkId,
    /// The joiner's new entry, with the stamp its join was given: what the other members
    /// are told.
    pub(crate) joined: Entry,
    /// This node's counter once the join was stamped, which the joiner moves past.
    pub(crate) counter: Stamp,
    /// This node's whole record, removal markers and the joiner's own entry included: what
    /// the joiner merges.
    pub(crate) entries: Vec<Entry>,
    /// Every member except the joiner, on the address this node has for it: who to tell.
    pub(crate) others: Vec<EndpointAddr>,
}

/// The file: [`RECORD_VERSION`] and the record.
#[derive(Serialize, Deserialize)]
struct StoredRecord {
    /// The shape of this file: [`RECORD_VERSION`].
    version: u32,
    /// This node's counter.
    counter: Stamp,
    /// The network ID as hex, or `null` for no network.
    network: Option<String>,
    /// One entry per other node, members and removal markers.
    nodes: Vec<StoredEntry>,
    /// The nodes removed from the network, as hex. Left out when there are none, so a record
    /// with none is the record an older build wrote, and an older build reads one with some by
    /// ignoring them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<EndpointId>,
}

/// One [`Entry`] as the file holds it.
#[derive(Serialize, Deserialize)]
struct StoredEntry {
    /// The node this entry is about, as hex.
    id: EndpointId,
    /// Where it was last known to be dialable.
    addr: StoredAddr,
    /// Its latest join or leave.
    change: StoredChange,
}

/// An [`Addr`] as the file holds it: the ID is the entry's, so only the addresses are here.
#[derive(Serialize, Deserialize)]
struct StoredAddr {
    stamp: Stamp,
    addrs: BTreeSet<TransportAddr>,
}

/// A [`Change`] as the file holds it.
#[derive(Serialize, Deserialize)]
struct StoredChange {
    status: StoredStatus,
    stamp: Stamp,
    /// The node that recorded the change, as hex.
    by: EndpointId,
}

/// A [`Status`] as the file holds it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StoredStatus {
    Joined,
    Left,
}

impl NetworkStore {
    /// Read the record at `path`, or start an empty one where the file is not there.
    /// `this_node` is the node the record belongs to, which every change it makes itself
    /// is recorded by.
    ///
    /// A record this build cannot read is an error, not an empty network: a node that
    /// silently started over would quietly stop trusting the members it had.
    pub(crate) fn open(path: PathBuf, this_node: NodeId) -> Result<NetworkStore> {
        // A `.tmp` left by a run killed between writing and renaming is not a record, and
        // nothing here reads it, so it goes before anything looks at the directory again.
        fs::remove_if_present(&temp_path(&path))?;

        let state = read_record(&path)?.unwrap_or_else(NetworkState::empty);

        Ok(NetworkStore {
            path,
            this_node,
            state: Mutex::new(state),
            advertised: Mutex::new(None),
            joining: Mutex::new(false),
            members_changed: OnceLock::new(),
            leaving: AtomicBool::new(false),
            #[cfg(test)]
            faults: Mutex::default(),
        })
    }

    /// Call `hear` with the members there are after every change to the record, under the
    /// record's lock: what keeps something that belongs to the members, such as who may run
    /// commands on this node, from outliving a member's leave or removal. Only the first call
    /// registers anything.
    ///
    /// `hear` must not call back into this store, and may take a lock of its own, which is then
    /// always taken after the record's: see [`with_members`](Self::with_members).
    pub(crate) fn on_members_changed(
        &self,
        hear: impl Fn(&BTreeSet<NodeId>) + Send + Sync + 'static,
    ) {
        let _ = self.members_changed.set(MembersChanged(Box::new(hear)));
    }

    /// The members of this node's network now: none in no network.
    pub(crate) fn member_ids(&self) -> BTreeSet<NodeId> {
        self.lock().member_ids()
    }

    /// Run `act` with the members there are, holding the record's lock for as long as it runs, so
    /// the members can't change in between: what adding something only a member may have does.
    pub(crate) fn with_members<T>(&self, act: impl FnOnce(&BTreeSet<NodeId>) -> T) -> T {
        let state = self.lock();
        act(&state.member_ids())
    }

    /// Run `act` while this node is in `network` and, when `member` is given, that node is a member
    /// by that join, holding the record's lock for as long as it runs, so neither can change in
    /// between: what keeping something a member gave does. `None`, without running `act`, when
    /// either isn't so.
    ///
    /// `act` must not call back into this store, and may take a lock of its own only when it is
    /// always taken after the record's, as [`with_members`](Self::with_members) says.
    pub(crate) fn while_member<T>(
        &self,
        network: NetworkId,
        member: Option<(NodeId, Change)>,
        act: impl FnOnce() -> T,
    ) -> Option<T> {
        let state = self.lock();
        if state.network != Some(network) {
            return None;
        }
        if let Some((node, join)) = member
            && state.member(node).map(|entry| entry.change) != Some(join)
        {
            return None;
        }
        Some(act())
    }

    /// What this node's network is, as `noos net` reports it.
    ///
    /// Only members are reported: a node that left is a removal marker in the record, and
    /// not a member. Every member is reported with `connection: None`: whether a link is
    /// open right now is something only a dial can tell, and links come with `ping`.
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

    /// Whether `node` is a member of this node's network.
    ///
    /// Membership from the record, which is stored rather than observed: `true` says this
    /// node trusts that node enough to answer it, not that anything is dialable now. A node
    /// that left is not a member. Only tests ask it on its own: the member protocol asks it as
    /// part of [`NetworkStore::greet`].
    #[cfg(test)]
    pub(crate) fn is_member(&self, node: NodeId) -> bool {
        self.lock().member(node).is_some()
    }

    /// Where this node would dial `node`, if it is a member: its membership and its dialable
    /// address, in one lookup.
    ///
    /// `None` means this node does not list `node` as a member, which is what lets it refuse
    /// to act on a node ID it does not trust before dialling anyone. A member whose record
    /// holds no addresses is still `Some`: it is a member, and it simply cannot be reached
    /// from what this node has, which is a thing the dial is what reports.
    pub(crate) fn member_addr(&self, node: NodeId) -> Option<EndpointAddr> {
        self.lock()
            .member(node)
            .map(|entry| entry.addr.addr.clone())
    }

    /// The network this node is in, or `None` for none.
    ///
    /// A join is refused before anyone is dialled on the strength of this, because a node
    /// is in one network at a time.
    pub(crate) fn network_id(&self) -> Option<NetworkId> {
        self.lock().network
    }

    /// This node's counter: the highest stamp it has given or heard of.
    pub(crate) fn counter(&self) -> Stamp {
        self.lock().counter
    }

    /// Merge `entries`, which a member sent, into the record, and save it.
    ///
    /// This is what an announcement does. Each entry keeps the stamp it came with, so an
    /// announcement that arrives late, after a newer leave for the same node, loses to that
    /// leave rather than re-adding the node. The counter moves past every stamp in it, and
    /// an entry about this node is dropped: a record holds the other nodes.
    pub(crate) fn merge(&self, entries: &[Entry]) -> Result<()> {
        let this_node = self.this_node;

        self.update(|state| {
            state.learn(this_node, 0, entries);
            Ok(())
        })
    }

    /// Admit `joiner`, whose counter is `joiner_counter`, to this node's network, starting
    /// one if it has none, and report what the joiner and the other members need: see
    /// [`Admitted`].
    ///
    /// The join is stamped above both this node's counter and the joiner's. Above this
    /// node's, so it wins over any leave this node holds for the joiner. Above the
    /// joiner's, so it wins over a leave of the joiner's own that this node never heard
    /// of: the joiner stamped that leave from its counter, so its counter is at least that
    /// stamp. Either way, a node that left can be invited again.
    ///
    /// A node already holding a record for `joiner` keeps one, with the address it was
    /// just offered. That is what makes a join whose answer was lost recoverable: the
    /// joiner is a member here whether the answer arrived or not, and joining again with
    /// a new code reports the same network instead of adding the node a second time.
    ///
    /// The record is saved before the answer is composed, so nothing the joiner is told
    /// about outlives the file that says it.
    ///
    pub(crate) fn accept_join(
        &self,
        joiner: EndpointAddr,
        joiner_counter: Stamp,
    ) -> Result<Admitted> {
        let node = NodeId::from(joiner.id);
        let by = self.this_node;

        self.update(|state| {
            // Removed for good: no code makes it a member again.
            if state.removed.contains(&node) {
                return Err(Error::Removed { node: by });
            }

            let network = state.network.unwrap_or_else(NetworkId::generate);
            state.network = Some(network);

            state.counter = state.counter.max(joiner_counter);
            let stamp = state.tick();
            let joined = Entry::joined(joiner, stamp, by);
            state.absorb(std::slice::from_ref(&joined));

            let others = state
                .members()
                .filter(|entry| entry.node != node)
                .map(|entry| entry.addr.addr.clone())
                .collect();

            Ok(Admitted {
                network,
                joined,
                counter: state.counter,
                entries: state.entries.clone(),
                others,
            })
        })
    }

    /// Record the join this node made: the network it joined, and the state its inviter
    /// answered with, which this node merges into its own.
    ///
    /// `counter` is the inviter's, and this node's counter moves past it and past every
    /// stamp in `entries`, so nothing this node stamps later loses to a change it was
    /// just told about. Removal markers are kept like any other entry: they are what stops
    /// an older member list from re-adding a node that left. An entry about this node is
    /// dropped, because a record holds the other nodes.
    ///
    /// Refused if this node is already in a *different* network. Two member lists merging
    /// into one network nobody agreed to is worse than refusing the join, and it is the
    /// same rule the local socket enforces before a join is even dialled.
    pub(crate) fn record_join(
        &self,
        network: NetworkId,
        counter: Stamp,
        entries: &[Entry],
    ) -> Result<()> {
        let this_node = self.this_node;

        self.update(|state| {
            match state.network {
                // Two member lists merging into one network nobody agreed to is worse than
                // refusing the join.
                Some(existing) if existing != network => {
                    return Err(Error::AlreadyInNetwork { network: existing });
                }
                _ => state.network = Some(network),
            }

            state.learn(this_node, counter, entries);

            Ok(())
        })
    }

    /// How to answer a hello: a dialler `dialler`, whose counter is `dialler_counter`,
    /// claiming `claimed`.
    ///
    /// Network first, then membership. A node not in `claimed` says so whoever asks, and
    /// says nothing about which network it is in, if any: the dialler records this node's
    /// leave from that answer, which is how a node that left is dropped by members it could
    /// not tell. Only then does membership matter: in the same network, a node this one does
    /// not list is refused.
    ///
    /// The "not in your network" counter is a fresh stamp above both counters, kept before it
    /// is answered. Example: the dialler holds this node joined at 9, recorded by its
    /// inviter, and this node's counter is 9 too. Answered with 9, the leave would tie with
    /// the join and lose or win on node IDs alone; answered with 10, it wins. And kept,
    /// because this node's next join has to be stamped above the leave the dialler now holds.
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
            // Checked again under the lock that writes: the network may have changed since.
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

    /// What this node sends first in a sync: its network, its counter and every entry,
    /// removal markers included. `None` when it is in no network, which has nothing to sync.
    pub(crate) fn sync_state(&self) -> Option<(NetworkId, Stamp, Vec<Entry>)> {
        let state = self.lock();
        let network = state.network?;

        Some((network, state.counter, state.entries.clone()))
    }

    /// Merge the state `sender` sent in a sync for `network`, save it, and report the merged
    /// counter and entries to answer with.
    ///
    /// `sender_addr` is the address the sender says it is on now, stamped with `counter`. It
    /// is merged into the sender's entry like any address, so the newer one wins. Only as
    /// the sender's own, and only into an entry this node has: an address naming another
    /// node, or one with nothing to dial, is ignored, and an address never adds a node.
    ///
    /// `None`, and nothing merged, if this node is not in `network`: lists for different
    /// networks are never merged, so a node can never be pulled into a stranger's network.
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

    /// Note that this node is about to advertise `current` as its own address in a sync,
    /// moving its counter on first if `current` is not what it advertised last.
    ///
    /// A sync's address is stamped with the sync's counter, and the newer address wins. A
    /// node that restarted on a new port may still have the counter it joined with, which
    /// is the stamp its members hold its old address at: the two would tie, and a tie is
    /// settled by the addresses themselves, so half the time the old one would win. Moving
    /// the counter first puts the new address above every address this node advertised
    /// before. The same address again moves nothing, so syncs do not spend stamps.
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

    /// Start a join this node is making, and read the counter its offer carries, until the
    /// returned [`JoinInFlight`] is dropped.
    ///
    /// The inviter stamps the join above that counter. Until the join is over, a hello for
    /// a network this node is not in is answered [`Greeting::Joining`], with no stamp,
    /// rather than "not in your network": that answer is stamped above this node's counter,
    /// so given now it could beat the join. Example: C offers with counter 4 and B stamps
    /// the join 5. B, restarting, said hello to C a moment earlier, and C, in no network yet,
    /// answers "not in your network" at 6. B records C's leave at 6 over the join at 5, and
    /// tells every member it syncs with. Read under the same lock as a hello is answered
    /// under, so no answer falls between the counter and the flag.
    pub(crate) fn start_join(&self) -> JoinInFlight<'_> {
        let state = self.lock();
        *self.joining() = true;

        JoinInFlight {
            store: self,
            counter: state.counter,
        }
    }

    /// Who this node dials as it starts: every member, on the address it has for it. Empty
    /// in no network, whatever the record holds: there is no network to say hello for.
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

    /// Every member, on the address this node has for it, with the join that made it one.
    /// Empty in no network.
    ///
    /// A member's join is what its hardware is kept under: a member that leaves and joins
    /// again has a new one, so nothing kept from before it left is shown for it.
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

    /// The join that made `node` a member of this node's network, or `None` when it is not
    /// one: this node is in no network, or does not list `node`, or `node` left.
    pub(crate) fn membership(&self, node: NodeId) -> Option<Change> {
        let state = self.lock();
        state.network?;

        state.member(node).map(|entry| entry.change)
    }

    /// Record that `node` left, at `stamp` and by `node` itself: what this node does when a
    /// member answers that it is not in this node's network.
    ///
    /// The answer came over a connection iroh authenticated as `node`, so it is `node`
    /// saying it, and only `node` can. The address this node had for it is kept with the
    /// marker.
    pub(crate) fn record_left(&self, node: NodeId, stamp: Stamp) -> Result<()> {
        self.update(|state| {
            let addr = state
                .entries
                .iter()
                .find(|entry| entry.node == node)
                .map(|entry| entry.addr.clone())
                .unwrap_or_else(|| Addr {
                    stamp: 0,
                    addr: EndpointAddr::new(node.into()),
                });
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

    /// Stamp this node's own leave with the next counter value, and keep that counter before
    /// anyone is told: the stamp has to stay used even if this node stops halfway. What
    /// [`commit_leave`](Self::commit_leave) does, without saving the leave itself.
    ///
    /// Reports the leave, recorded by this node, and the addresses of the members to tell.
    /// `None`, with nothing changed, when this node is in no network. The network itself is
    /// kept until [`forget_network`](Self::forget_network): the members are told over member
    /// connections, which start with a hello for this network.
    #[cfg(test)]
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

    /// Whether `node` was removed from this node's network.
    pub(crate) fn is_removed(&self, node: NodeId) -> bool {
        self.lock().removed.contains(&node)
    }

    /// Remove `node` from this node's network, for good, and save it: what `noos remove` does.
    ///
    /// Refused, changing nothing, in this order: this node is in no network; `node` is this
    /// node; `node` is not a member, which a node removed already is not.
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

    /// The network this node is in and every node removed from it that this node knows of:
    /// what it gives a member. `None` in no network.
    pub(crate) fn removals(&self) -> Option<(NetworkId, Vec<NodeId>)> {
        let state = self.lock();
        let network = state.network?;

        Some((network, state.removed.iter().copied().collect()))
    }

    /// Keep the removals `from` gave for `network`, save them, and report the ones this node
    /// did not know of.
    ///
    /// Taken only from a member: a node this node is in another network from, doesn't list, or
    /// removed, gives nothing, and `None` says so. A removal of this node itself is not kept,
    /// because a record holds the other nodes.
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

    /// Forget the network: its ID, every entry, removal markers included, and every removal.
    /// The counter is kept, so a later join is stamped above the leave the members hold for
    /// this node. What [`commit_leave`](Self::commit_leave) and
    /// [`finish_leave`](Self::finish_leave) do together, telling nobody.
    #[cfg(test)]
    pub(crate) fn forget_network(&self) -> Result<()> {
        self.update(|state| {
            forget(state);
            Ok(())
        })
    }

    /// Leave the network, as far as the saved record goes: stamp this node's leave with the next
    /// counter value, and save the record without the network, keeping the counter. Before the
    /// record is saved, `stage` runs with the network and the counter as they are saved now,
    /// under the record's lock, so neither changes in between: what is saved with the network
    /// and must be put out of the way of a later join first, as its name is.
    ///
    /// Reports the leave, recorded by this node, and the addresses of the members to tell, or
    /// [`LeaveSaved::NotInNetwork`], with nothing changed and `stage` not run, when this node is
    /// in no network. Fails, with the record as it was, when `stage` fails or the record can't be
    /// saved: a save that fails after the new record replaced the old one, as when syncing the
    /// folder fails, puts the old one back. Should that fail too, the record is saved without the
    /// network, so the leave goes on, with both errors in [`LeaveSaved::Saved::unrestored`].
    ///
    /// The network stays in memory until [`finish_leave`](Self::finish_leave): the members are
    /// told over member connections, which start with a hello for this network. Until then
    /// changes, such as what that hello learns, stay in memory, so none saves the network again,
    /// and a node that stops halfway starts out of it.
    pub(crate) fn commit_leave(
        &self,
        stage: impl FnOnce(NetworkId, Stamp) -> std::result::Result<(), Failed>,
    ) -> std::result::Result<LeaveSaved, Failed> {
        let mut state = self.lock();
        let Some(network) = state.network else {
            return Ok(LeaveSaved::NotInNetwork);
        };
        stage(network, state.counter)?;

        let mut kept = state.clone();
        let left = Change {
            stamp: kept.tick(),
            by: self.this_node,
            status: Status::Left,
        };
        let members = kept
            .members()
            .map(|entry| entry.addr.addr.clone())
            .collect();

        let mut saved = kept.clone();
        forget(&mut saved);
        let unrestored = match self.save_leave(&saved) {
            Ok(()) => None,
            Err(Unsaved::Before(failed)) => return Err(failed),
            // The old record went back where a reader looks, synced or not: as good as unchanged.
            Err(Unsaved::After(err)) => match self.save_leave(&state) {
                Ok(()) | Err(Unsaved::After(_)) => return Err(Failed::new(err)),
                Err(Unsaved::Before(restore)) => Some(Box::new((err, restore))),
            },
        };
        *state = kept;
        self.leaving.store(true, Ordering::SeqCst);

        Ok(LeaveSaved::Saved {
            left,
            members,
            unrestored,
        })
    }

    /// Save `state` for a leave: [`save_record`], failing as a test asked.
    fn save_leave(&self, state: &NetworkState) -> std::result::Result<(), Unsaved> {
        #[cfg(test)]
        let fault = self.faults.lock().expect("faults lock").pop_front();
        #[cfg(not(test))]
        let fault = None;
        save_record_failing(&self.path, state, fault)
    }

    /// Make the next saves of a leave fail, one fault each, in order: see
    /// [`commit_leave`](Self::commit_leave).
    #[cfg(test)]
    pub(crate) fn fail_next_saves(&self, faults: &[Fault]) {
        self.faults
            .lock()
            .expect("faults lock")
            .extend(faults.iter().copied());
    }

    /// Forget, in memory too, the network [`commit_leave`](Self::commit_leave) saved the record
    /// without, once the members were told. The record is saved again for the counter the hello
    /// may have moved; should that fail, the saved one is already without the network.
    pub(crate) fn finish_leave(&self) {
        let mut state = self.lock();
        self.leaving.store(false, Ordering::SeqCst);
        forget(&mut state);
        let _ = write_record(&self.path, &state);

        if let Some(hear) = self.members_changed.get() {
            (hear.0)(&state.member_ids());
        }
    }

    /// Apply `change` to the record, save it, and report what `change` returned.
    ///
    /// This is the only way the record changes, so a change is never left in memory with
    /// the file behind it: it is written first, and one that cannot be written is not
    /// applied at all, leaving memory and file agreeing on the older state. A `change`
    /// that refuses for a reason of its own is not applied either, so "this node is
    /// already in another network" leaves the record exactly as it was.
    pub(crate) fn update<T>(
        &self,
        change: impl FnOnce(&mut NetworkState) -> Result<T>,
    ) -> Result<T> {
        // Held for the whole change, write included, so one change cannot overwrite
        // another's copy of the record. The write is a short local file write, and no
        // `await` happens under this lock.
        let mut state = self.lock();

        // A copy, which only becomes the record once it has been written: a change that
        // refuses for a reason of its own, or whose write fails, is dropped with the copy,
        // so memory and file both keep saying the older state and a node never claims a
        // membership a restart would lose.
        let mut candidate = state.clone();

        let done = change(&mut candidate)?;

        candidate.entries.sort_by_key(|entry| entry.node);
        // A change that changed nothing is not written: the file already says it, and a node
        // that has never been in a network keeps having no file.
        if candidate != *state {
            // While leaving, the record without the network is the one saved: see
            // `commit_leave`.
            if !self.leaving.load(Ordering::SeqCst) {
                write_record(&self.path, &candidate)?;
            }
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

/// Save `state` to `path`: a new private file, synced, renamed over the record, and the
/// directory synced so the rename itself holds.
///
/// A leftover `temp_path` is cleared first: `create_private_file` refuses a name that is
/// already taken, and a previous run killed part-way is exactly how it can be.
fn write_record(path: &Path, state: &NetworkState) -> Result<()> {
    save_record(path, state).map_err(Unsaved::into_error)
}

/// [`write_record`], telling a failure before the new record replaced the old one from one after.
/// A failure before removes the part written; should that fail, it says so.
fn save_record(path: &Path, state: &NetworkState) -> std::result::Result<(), Unsaved> {
    save_record_failing(path, state, None)
}

/// [`save_record`], failing as `fault` says, which only tests give.
fn save_record_failing(
    path: &Path,
    state: &NetworkState,
    fault: Option<Fault>,
) -> std::result::Result<(), Unsaved> {
    let bytes = serde_json::to_vec_pretty(&to_stored(state)).map_err(|err| {
        Unsaved::Before(Failed::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} could not be encoded: {err}", path.display()),
        )))
    })?;
    let fault_error = || Error::Io(std::io::Error::other("a fault a test asked for"));

    let temp = temp_path(path);
    fs::remove_if_present(&temp).map_err(|err| Unsaved::Before(Failed::new(err)))?;

    let mut file =
        fs::create_private_file(&temp).map_err(|err| Unsaved::Before(Failed::new(err)))?;
    let written = (|| -> Result<()> {
        if matches!(fault, Some(Fault::BeforeReplacing | Fault::TempStays)) {
            file.write_all(&bytes[..bytes.len() / 2])?;
            return Err(fault_error());
        }
        file.write_all(&bytes)?;
        // The contents are durable before the rename puts them where a reader looks.
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if let Err(err) = written {
        let mut failed = Failed::new(err);
        let removed = match fault {
            Some(Fault::TempStays) => Err(fault_error()),
            _ => fs::remove_if_present(&temp),
        };
        if let Err(err) = removed {
            failed.not_removed(&temp, err);
        }
        return Err(Unsaved::Before(failed));
    }

    if fault == Some(Fault::AfterReplacing) {
        return Err(Unsaved::After(fault_error()));
    }
    if let Some(dir) = path.parent() {
        fs::sync_dir(dir).map_err(Unsaved::After)?;
    }

    Ok(())
}

/// Read the record at `path`. `Ok(None)` means the file is not there, which is the whole
/// meaning of "this node has never been in a network".
///
/// A file that is there but is not a record this build understands is an error: starting
/// over would quietly drop the members this node trusted.
fn read_record(path: &Path) -> Result<Option<NetworkState>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(Error::Io(err)),
    };

    // The version comes off first, before the record is read as this build's shape: a
    // newer shape may be missing fields this one needs, and "version 3 is not a shape
    // this build reads" is the true report, not "missing field `nodes`".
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

    if given != RECORD_VERSION as u64 {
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

/// The file's contents as a record: the network ID parsed from hex, and the entries in
/// the order the record is kept in.
///
/// The counter is moved past every stamp the file holds, so a file edited by hand cannot
/// make this node give a change a stamp it has already seen.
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

    let mut state = NetworkState {
        counter: stored.counter,
        network,
        entries: Vec::new(),
        removed: stored.removed.into_iter().map(NodeId::from).collect(),
    };
    // Through the merge, which sorts the entries, keeps one per node, and moves the counter.
    state.absorb(&entries);

    Ok(state)
}

/// The record as the file holds it.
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
    }
}

/// A record on disk that this build cannot use.
fn unreadable_record(message: String) -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        message,
    ))
}

/// Forget the network in `state`, keeping the counter: what leaving does to the record.
fn forget(state: &mut NetworkState) {
    state.network = None;
    state.entries.clear();
    state.removed.clear();
}

/// The file a half-finished write leaves behind.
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

    /// A node ID that is a real ed25519 key, so it behaves like a member's.
    fn node(seed: u8) -> NodeId {
        NodeId::from(SecretKey::from_bytes(&[seed; 32]).public())
    }

    /// The node the store under test belongs to.
    fn me() -> NodeId {
        node(200)
    }

    /// A member's address on its own, which is what an announcement carries.
    fn addr(node: NodeId, port: u16) -> EndpointAddr {
        EndpointAddr::from_parts(
            node.into(),
            [TransportAddr::Ip(SocketAddr::from((
                Ipv4Addr::LOCALHOST,
                port,
            )))],
        )
    }

    /// An entry for `node` with `status` at `stamp`, recorded by [`me`], on `port` learned
    /// at the same stamp.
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

    /// A member: `node` joined at `stamp`, dialable on `port`.
    fn joined(node: NodeId, port: u16, stamp: Stamp) -> Entry {
        entry(node, port, Status::Joined, stamp)
    }

    /// A network ID, so tests do not depend on [`NetworkId::generate`].
    fn network_id(seed: u8) -> NetworkId {
        NetworkId::from_bytes([seed; NetworkId::LEN])
    }

    /// A record path in a fresh temp directory, which the store must not assume exists.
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

    /// Put a network with two members in the record.
    fn fill(store: &NetworkStore) {
        store
            .update(|state| {
                state.network = Some(network_id(7));
                state.absorb(&[joined(node(1), 44300, 1), joined(node(2), 44301, 2)]);
                Ok(())
            })
            .expect("save a network record");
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

        // Not an empty network: a node that started over would quietly stop trusting
        // its members.
        assert!(
            matches!(err, Error::Io(_)),
            "expected a report about the record, got {err:?}"
        );
        assert!(
            format!("{err}").contains("version"),
            "and it should name the version it could not read: {err}",
        );
    }

    /// Version 1 had no stamps and no removal markers. Nobody runs it yet, so it is
    /// refused rather than upgraded.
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

    /// Version first, so a shape this build does not know is named as one even when it is
    /// missing fields this build would need.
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

    /// A run killed between writing the temp file and renaming it leaves the temp file
    /// behind. The record it was replacing is still the record.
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

    /// A change whose write fails is not applied: memory never claims more than the file.
    ///
    /// Unix only, because a mode is how this makes the write fail.
    #[cfg(unix)]
    #[test]
    fn a_change_that_cannot_be_saved_is_not_applied() {
        use std::os::unix::fs::PermissionsExt;

        let dir = Dir::new();
        let first = dir.open();
        fill(&first);
        let before = first.lock().clone();

        // A directory this node may not write to, which is how the write really fails.
        std::fs::set_permissions(dir.0.path(), std::fs::Permissions::from_mode(0o500))
            .expect("make the directory unwritable");

        let result = first.merge(&[joined(node(3), 44302, 3)]);

        // Writable again before anything else, including the temp dir being removed.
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

        // Pushed in the opposite order to the one they sort to.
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

    /// Whether a node may be answered at all is what the record says, not whether
    /// anything is dialable right now.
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

    /// A node that left stays in the record as a removal marker, and is not a member by
    /// any of the ways the store answers that.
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

    /// A joiner is not told about nodes that left, and they are not announced to.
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

    /// Every join this node admits is stamped with the next value of its counter.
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

    /// A file whose counter is behind its own stamps, which only a hand edit makes, is
    /// read with the counter moved past them.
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

    /// A node that left keeps its counter, so a later join is stamped above its own leave.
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

    /// What an announcement does to the record.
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

    /// What a join does to the node that admits it.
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

    /// A joiner is told the members it has never met, and not itself.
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

    /// The lost-answer case, in the record: joining twice lists the node once.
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

        // The second join's address won, because it is the one that just worked.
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

    /// A node that left can be invited again: the inviter stamps the join above the leave
    /// it holds.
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

    /// The joiner's counter is at least the stamp of any leave it made, so a join stamped
    /// above it beats that leave everywhere, including at members that heard of the leave
    /// when this node did not.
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

        // At a member that holds the joiner's leave at 10, the join wins.
        let elsewhere = membership::merge(
            &[entry(node(3), 44302, Status::Left, 10)],
            std::slice::from_ref(&admitted.joined),
        );
        assert!(elsewhere[0].is_member(), "{elsewhere:?}");
    }

    /// A joiner whose counter is behind this node's does not pull the stamp back.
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

    /// The joiner is handed the whole record, its own new entry included.
    #[test]
    fn accepting_a_join_hands_over_the_whole_record() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);

        let admitted = store.accept_join(addr(node(3), 44302), 0).expect("admit");

        assert_eq!(admitted.entries, store.lock().entries);
        assert!(admitted.entries.contains(&admitted.joined), "{admitted:?}");
    }

    /// A join announced late, after this node heard a newer leave for the same node, loses
    /// to the leave: the announcement keeps the stamp it was given.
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

    /// An announcement is merged with the stamp it came with, not one of this node's.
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

    /// An entry about this node is not kept, because a record holds the other nodes, but
    /// its stamp was still heard.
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

    /// What a join does to the node that made it.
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

    /// The joiner keeps removal markers, drops its own entry, and moves its counter past
    /// every stamp it was told and past its inviter's counter.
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

    /// A node is in one network: the record refuses to merge another one into it.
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

    /// Announcing a member again says where it is now, rather than listing it twice.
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

    /// A hello for this node's network from a member is welcomed with the network and the
    /// counter, and changes nothing.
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

    /// A hello for this node's network from a node it does not list is refused.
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

    /// A hello for a network this node is not in is answered with a counter above the
    /// dialler's and this node's, which this node keeps: the dialler records this node's
    /// leave at it, so it has to beat every join the dialler holds for this node, and this
    /// node's own later stamps have to beat it.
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

    /// The same for a node in no network at all.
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

    /// A counter at the very top does not overflow: it stays there.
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

    /// A sync for this node's network merges the other side's state and answers with this
    /// node's, merged.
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

    /// A sync for any other network is not merged.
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

    /// What this node sends first in a sync: its network, counter and entries.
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

    /// A member that says it is not in this node's network is recorded as having left, at
    /// the stamp it gave and by itself, keeping the address this node had for it.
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

    /// Leaving starts with a stamp: the next counter value, kept before anyone is told, on
    /// a leave recorded by this node. It comes with who to tell, and changes nothing else.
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

    /// Only members are told: a node that already left is not one to tell.
    #[test]
    fn a_leave_is_told_to_members_only() {
        let dir = Dir::new();
        let store = dir.open();
        fill(&store);
        store.record_left(node(1), 5).expect("record a leave");

        let (_, members) = store.stamp_leave().expect("save").expect("in a network");

        assert_eq!(members, [addr(node(2), 44301)]);
    }

    /// In no network there is nothing to leave, and nothing is stamped.
    #[test]
    fn a_node_in_no_network_stamps_no_leave() {
        let dir = Dir::new();
        let store = dir.open();

        assert_eq!(store.stamp_leave().expect("nothing to save"), None);
        assert_eq!(store.counter(), 0);
        assert!(!dir.path().exists(), "nothing written");
    }

    /// Forgetting the network drops the network ID and every entry, removal markers
    /// included, and keeps the counter, on disk too.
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

    /// The entry for `node`, members and removal markers alike.
    fn entry_for(store: &NetworkStore, node: NodeId) -> Option<Entry> {
        store
            .lock()
            .entries
            .iter()
            .find(|entry| entry.node == node)
            .cloned()
    }

    /// A sync carries the sender's own address, stamped with the sync's counter, and it
    /// replaces an older one this node had: the sender is the one that knows where it is.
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

    /// An address is merged like any other: one older than what this node holds loses.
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

    /// Only the sender's own address is taken: one naming another node moves nobody.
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

    /// An address with nothing in it to dial is no update: taking it would leave the member
    /// unreachable on the strength of an address that says nothing.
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

    /// An address only updates an entry this node has: it never adds a node.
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

    /// Advertising an address this node has not advertised before moves its counter, so the
    /// address is stamped above every address it advertised earlier: a node that restarted
    /// on a new port with the same counter would otherwise tie with its old address.
    /// Advertising the same address again does not.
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

    /// Who a node dials as it starts: every member, on the address it has for it. Nobody
    /// when it is in no network, whatever its record holds, and never a node that left.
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

    /// Removing a member keeps its entry and stops it being a member by every way the store
    /// answers that, on disk too.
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

    /// A removed node's hello is refused like a stranger's.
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

    /// What `remove` refuses, in order, changing nothing.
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

    /// A removed node is not admitted again, whatever code it holds, and nothing changes.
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

    /// A join stamped above everything, from a member that admitted the node before it heard of
    /// the removal, doesn't make it a member again.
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

    /// Removals are taken from members only, kept once learned, and reported as what was new.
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

        // A member removed here gives nothing any more.
        assert_eq!(
            store
                .learn_removals(network_id(7), node(2), &[node(1)])
                .expect("nothing"),
            None,
        );
        assert!(store.is_member(node(1)));
        assert_eq!(dir.open().removals(), store.removals(), "kept on disk");
    }

    /// The record names removals only when there are some, as hex node IDs, and is still
    /// version 2.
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

    /// Leaving forgets the removals with the rest of the network.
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
