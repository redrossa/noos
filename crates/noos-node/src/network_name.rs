//! A network's name: the short name every member of a network shares, such as `reno`, so that its
//! services can be named under it, as in `basalt.reno.noos`.
//!
//! # What a name is
//!
//! The same as a node's name ([`NodeName`](crate::NodeName)): 1 to [`NetworkName::MAX_LEN`]
//! lowercase ASCII letters, digits and `-`, not starting or ending with `-`.
//!
//! # Who sets it
//!
//! A network has no name until a member sets one with `noos net name <NAME>`, and any member may
//! set it or clear it with `noos net name --clear`. A node in no network has no network to name,
//! and refuses both with [`Error::NotInNetwork`](crate::Error::NotInNetwork).
//!
//! # Who knows it
//!
//! Every member learns the name, and each change to it, within 10 seconds while both run and can
//! reach each other. A member that was offline, and a node that joins the network, learn it when
//! they next reach any member that has it, not only the member that made the change: a member
//! passes on the name it has. A member on noos 0.1.40 or earlier neither learns it nor passes it
//! on, and nothing else changes for it.
//!
//! # Changes made apart
//!
//! Members that can't reach each other may each set or clear the name. Every member ends with the
//! change made last. A clear is a change like any other, with no name.
//!
//! Two changes are of two kinds. One may *supersede* the other: its maker had seen the other, or a
//! change that superseded it, when it made it. Then it wins, even when its maker's clock is behind.
//! Or they were made *apart*, neither maker having seen the other's: then the one whose maker's
//! clock read later wins, and of two made at the same time, the one from the greater node ID. How
//! many changes each member made before doesn't matter:
//!
//! ```text
//! A and B both hold "seen", made by a clock ahead of theirs
//! A, at 3000: "first", then at 3100: "second"      B, apart, at 4000: a clear
//! "second" supersedes "first"; "second" and the clear were made apart
//! they meet  ->  both have the clear: 4000 is later than 3100
//! ```
//!
//! To tell the two kinds apart, each change carries, for every member, the newest change of that
//! member's it supersedes ([`NameChange::seen`]). Those can't be put in one order every member
//! agrees on: B may supersede A with its clock behind A's while C, made apart from both, has a
//! clock between theirs; A beats C, C beats B, and B beats A. So a node holds every change no
//! other change it has seen supersedes ([`merge_frontier`]), and shows the one made last of those
//! ([`shown`]). Members that have seen the same changes hold the same ones, in whatever order they
//! saw them, so they show the same name. Setting or clearing the name supersedes all of them.
//!
//! # What is kept
//!
//! The change a node holds is kept in its data folder across restarts, with the network it belongs
//! to. Leaving forgets it, and a node that then joins another network takes that network's name,
//! or none: the name it had is never given to the new network.

/// A network's name: 1 to [`MAX_LEN`](Self::MAX_LEN) lowercase ASCII letters, digits and `-`, not
/// starting or ending with `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NetworkName(String);

impl NetworkName {
    /// The longest a name may be, in characters.
    pub const MAX_LEN: usize = 32;

    /// The name, as it was given.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for NetworkName {
    type Err = Error;

    /// 1 to [`MAX_LEN`](Self::MAX_LEN) lowercase ASCII letters, digits and `-`, not starting or
    /// ending with `-`, exactly as [`NodeName`](crate::NodeName) reads a name; anything else is
    /// [`Error::InvalidNetworkName`] with `input` as it was given.
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let invalid = || Error::InvalidNetworkName {
            input: input.to_owned(),
        };
        let len = input.chars().count();
        if input.is_empty()
            || len > Self::MAX_LEN
            || !input
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            || input.starts_with('-')
            || input.ends_with('-')
        {
            return Err(invalid());
        }
        Ok(NetworkName(input.to_owned()))
    }
}

impl fmt::Display for NetworkName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One setting or clearing of a network's name, as the member that made it recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NameChange {
    /// Which of its maker's changes it is: above every one it made before. See [`next_stamp`].
    pub(crate) stamp: u64,
    /// What the clock of the member that made it read when it made it, in milliseconds since the
    /// Unix epoch.
    pub(crate) clock: u64,
    /// The member that made it, which decides between changes made apart at the same clock.
    pub(crate) by: NodeId,
    /// The name it set, or `None` for a clear.
    pub(crate) name: Option<NetworkName>,
    /// For each member, the stamp of its newest change this one supersedes, this one included.
    pub(crate) seen: BTreeMap<NodeId, u64>,
}

impl NameChange {
    /// Whether `self` supersedes `other`: its maker had seen `other`, or a change that superseded
    /// it, when it made it.
    pub(crate) fn supersedes(&self, other: &NameChange) -> bool {
        !self.same_change(other)
            && self
                .seen
                .get(&other.by)
                .is_some_and(|stamp| *stamp >= other.stamp)
    }

    /// Whether `self` and `other` are one change: made by one member with one stamp.
    fn same_change(&self, other: &NameChange) -> bool {
        self.by == other.by && self.stamp == other.stamp
    }

    /// Of `self` and `other`, the one that wins: the one that supersedes the other, or, of two
    /// made apart, the one whose maker's clock read later, and of two with the same clock, the one
    /// made by the greater node ID. The same answer whichever of the two is `self`.
    ///
    /// Two changes made apart by one node at one clock can't be made, since a node stamps each
    /// change above the last; the merge still picks one the same way everywhere, the greater by
    /// [`NetworkName`]'s order, with a clear below any name.
    pub(crate) fn newer(self, other: NameChange) -> NameChange {
        use std::cmp::Ordering;

        if self.supersedes(&other) {
            return self;
        }
        if other.supersedes(&self) {
            return other;
        }
        match (self.clock, self.by).cmp(&(other.clock, other.by)) {
            Ordering::Greater => self,
            Ordering::Less => other,
            Ordering::Equal => {
                if (&self.name, &self.seen) >= (&other.name, &other.seen) {
                    self
                } else {
                    other
                }
            }
        }
    }
}

/// The stamp a node gives a change it makes when its clock reads `now_ms`, in milliseconds since
/// the Unix epoch, and the highest stamp of its own changes it has seen or made is `newest_seen`:
/// `now_ms`, or `newest_seen + 1` when that is higher.
pub(crate) fn next_stamp(now_ms: u64, newest_seen: u64) -> u64 {
    now_ms.max(newest_seen.saturating_add(1))
}

/// The change `by` makes when it sets the name to `name`, or clears it with `None`, while its clock
/// reads `now_ms` and it holds `held`: a change that supersedes every one of them, and every one
/// `before` records, stamped above `floor`, the highest stamp `by` gave a change before.
///
/// `before` is what the last change `by` made in this network had seen, and `held` alone isn't
/// enough: a node that left forgot its changes, which members may still hold. Stamped only above
/// `held`, a change it makes after joining again could take the stamp of one it made before, which
/// a member saw, and that member's changes would wrongly supersede it. And it supersedes its
/// own earlier change, so it must supersede all that one did: else a copy of a name that change
/// cleared would come back, or not, by the order changes arrive in.
pub(crate) fn make_change(
    floor: u64,
    before: &BTreeMap<NodeId, u64>,
    now_ms: u64,
    held: &[NameChange],
    by: NodeId,
    name: Option<NetworkName>,
) -> NameChange {
    let mut seen: BTreeMap<NodeId, u64> = before.clone();
    for change in held {
        for (node, stamp) in &change.seen {
            let newest = seen.entry(*node).or_default();
            *newest = (*newest).max(*stamp);
        }
    }
    let stamp = next_stamp(now_ms, seen.get(&by).copied().unwrap_or(0).max(floor));
    seen.insert(by, stamp);

    NameChange {
        stamp,
        clock: now_ms,
        by,
        name,
        seen,
    }
}

/// What a node holds after it takes `incoming` while holding `held`: every change of both that no
/// other one of them supersedes, in one order, so nodes that took the same changes hold the same.
pub(crate) fn merge_frontier(held: &[NameChange], incoming: &[NameChange]) -> Vec<NameChange> {
    let mut all: Vec<NameChange> = Vec::new();
    for change in held.iter().chain(incoming) {
        match all.iter_mut().find(|kept| kept.same_change(change)) {
            // One change can't come in two versions; should it, every node keeps the same one.
            Some(kept) => {
                if (&change.name, &change.seen) > (&kept.name, &kept.seen) {
                    *kept = change.clone();
                }
            }
            None => all.push(change.clone()),
        }
    }

    let mut frontier: Vec<NameChange> = all
        .iter()
        .filter(|change| !all.iter().any(|other| other.supersedes(change)))
        .cloned()
        .collect();
    frontier.sort_by_key(|change| (change.by, change.stamp));
    frontier
}

/// The change a node holding `held` shows: of changes none of which supersedes another, the one
/// whose maker's clock read latest, then the greater node ID.
pub(crate) fn shown(held: &[NameChange]) -> Option<NameChange> {
    held.iter().cloned().reduce(NameChange::newer)
}

// # Sharing it
//
// `noos/netname/1`, apart from the other protocols so that a node on noos 0.1.40 or earlier,
// which doesn't speak it, simply refuses the dial and nothing else changes for it:
//
// ```text
// dialler                                    answerer
// NetworkName { network }, Change.., End  ->   merges the changes with what it holds, then
//                              <-   Answer, Change.., End
// ```
//
// Each side gives every change it holds, one to a frame, a change too large for one followed by
// frames of what it had seen, since a node's changes can take any number of frames: see
// [`send_changes`]. There is no limit on how many, only on how long each frame may take
// ([`STEP_LIMIT`]): a limit a node's own changes could outgrow would keep it from giving them to
// a joining node at all. The answerer refuses a dialler that isn't a member before it reads any
// change.
//
// An answerer that isn't a member of the network the dialler claims closes with a reason and
// sends nothing. A dialler keeps the answer only when the answerer is still a member by the join
// it was dialled for: a member removed while the exchange is in flight still thinks it is in the
// network, so it answers, and what it gave is dropped.
//
// Both halves are bound to one network: the dialler reads what it gives for the network and join
// it planned the dial for, and gives nothing when it has left that network since, as it may have
// while a slow dial connected; the answerer keeps a change only for the network the dialler
// claims, and only while it is still in it.
//
// A node counts a member as up to date at a generation only on evidence the member has the
// changes: an answer the dialler took, or, for the answerer, a request that gave the very changes
// it holds. An answer that was sent is no such evidence: it is only queued, and may be lost.
//
// One exchange covers both directions, and every change a node makes or takes bumps a
// generation: a node dials every member it hasn't exchanged with at the current generation, so
// a change reaches every member within a few exchanges, and a member that was offline or joins
// is dialled like any other. A member that can't be reached is tried again every [`RETRY`],
// every [`TICK`] at most.
//
// # What is kept
//
// The changes a node holds live in [`Config::network_name_path`](crate::Config::network_name_path),
// with the network it was made for, and is read back only while the node is in that network:
// leaving removes it, and a network joined after has its own or none. A leave stages it first,
// and a node that stopped before its leave was saved takes it back when it starts again: see
// [`NetworkNameStore::commit_leave`].
//
// The highest stamp a node gave a change lives apart, in
// [`Config::network_name_history_path`](crate::Config::network_name_history_path), and leaving keeps
// it. A node that left forgets its changes, but its members may still hold them:
//
// ```text
// A, its clock fast, names it at 5000; B takes it, so B's changes have seen A's 5000
// A leaves, starts again, joins again; B clears at 3000; A, apart, names it at 4000
// stamped above what A holds (nothing): 4000, which B's clear has seen  ->  the clear wins
// stamped above 5000 too: 5001, which B's clear hasn't seen  ->  made apart, A's 4000 wins
// ```
//
// With it lives, for each network the node changed the name of, what its last change there had
// seen, and a new change there sees all of that too. A change supersedes its maker's earlier
// ones, so it has to supersede all they did:
//
// ```text
// C names it "old" at 5000; A takes it and clears it at 3000, its clear having seen "old"
// A leaves, starts again, joins again, and names it "new" at 4000: "new" supersedes the clear
// "new" seeing only itself: "old" arriving after "new" isn't superseded, and wins by its clock
// "new" seeing what the clear saw: "old" is superseded, whatever order the three arrive in
// ```

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    io::Write,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{Connection, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::Notify,
    task::JoinSet,
    time::{Instant, timeout},
};

use crate::{
    Error, NetworkId, NodeId, Result, frame, fs,
    key_exchange::{self, Dialled},
    membership::Change,
    network_store::{Failed, Fault, LeaveSaved, NetworkStore, Unsaved},
};

/// The ALPN members exchange the network's name on.
pub(crate) const NETWORK_NAME_ALPN: &[u8] = b"noos/netname/1";

/// How often a node looks for members it hasn't exchanged the network's name with at the current
/// generation, when nothing wakes it sooner.
const TICK: Duration = Duration::from_secs(1);

/// How long a node waits before dialling again a member it couldn't exchange the name with.
const RETRY: Duration = Duration::from_secs(2);

/// How long one step of an exchange may take: the dial, or sending or reading one frame. What a
/// member that isn't there costs. A limit on each step, not on the whole: an exchange carries all
/// the changes a node holds, as many frames as they take, and may take as long as they need while
/// the other side keeps up.
const STEP_LIMIT: Duration = Duration::from_secs(4);

/// The most node IDs, of what a change had seen, one frame carries: 1,024 of at most 42 bytes
/// each, with the rest of the change, well within [`frame::MAX_PAYLOAD`].
const SEEN_PER_FRAME: usize = 1024;

/// How many node IDs, of what the changes it read had seen, a node reads before it drops those
/// that another it read supersedes: see [`Reader`].
const COMPACT_AFTER: usize = 1 << 18;

/// Why a node closed a network name connection: the dialler is not a member of its network.
const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// The reason sent with [`CLOSE_NOT_MEMBER`].
const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// Why a node hung up on an exchange: it is over.
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// The shape of [`Config::network_name_path`](crate::Config::network_name_path).
const FILE_VERSION: u32 = 3;

/// The shape of [`Config::network_name_history_path`](crate::Config::network_name_history_path).
const HISTORY_VERSION: u32 = 1;

/// A message on `noos/netname/1`.
#[derive(Debug, Serialize, Deserialize)]
enum NetworkNameMessage {
    /// What the dialler starts with: the network it claims to be a member of. The changes it
    /// holds for it follow.
    NetworkName { network: [u8; NetworkId::LEN] },
    /// What the answerer starts with, once it has kept the dialler's changes. Its own, merged
    /// with them, follow.
    Answer,
    /// One of the changes a side holds, with the first [`SEEN_PER_FRAME`] node IDs of what it had
    /// seen: see [`send_changes`].
    Change(WireChange),
    /// The next node IDs of what the last change had seen.
    Seen(Vec<([u8; 32], u64)>),
    /// The last change has been sent.
    End,
}

/// A [`NameChange`] as it travels.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct WireChange {
    stamp: u64,
    clock: u64,
    by: [u8; 32],
    name: Option<String>,
    seen: Vec<([u8; 32], u64)>,
}

impl From<&NameChange> for WireChange {
    fn from(change: &NameChange) -> Self {
        Self {
            stamp: change.stamp,
            clock: change.clock,
            by: *EndpointId::from(change.by).as_bytes(),
            name: change.name.as_ref().map(NetworkName::to_string),
            seen: change
                .seen
                .iter()
                .map(|(node, stamp)| (*EndpointId::from(*node).as_bytes(), *stamp))
                .collect(),
        }
    }
}

/// The change `wire` gives, or `None` when its name isn't a name, a node ID in it isn't an ID, or
/// it doesn't count itself as seen. `ids` holds the IDs read so far, since reading one checks it is
/// a key, and the same few IDs come up in every change.
fn decode(wire: WireChange, ids: &mut HashMap<[u8; 32], Option<NodeId>>) -> Option<NameChange> {
    let name = match &wire.name {
        Some(text) => Some(text.parse().ok()?),
        None => None,
    };
    let mut node = |bytes: [u8; 32]| {
        *ids.entry(bytes)
            .or_insert_with(|| EndpointId::from_bytes(&bytes).ok().map(NodeId::from))
    };
    let by = node(wire.by)?;
    let seen = wire
        .seen
        .iter()
        .map(|(bytes, stamp)| Some((node(*bytes)?, *stamp)))
        .collect::<Option<BTreeMap<_, _>>>()?;
    (seen.get(&by) == Some(&wire.stamp)).then_some(NameChange {
        stamp: wire.stamp,
        clock: wire.clock,
        by,
        name,
        seen,
    })
}

/// `changes` as they travel, each in one piece.
#[cfg(test)]
fn to_wire(changes: &[NameChange]) -> Vec<WireChange> {
    changes.iter().map(WireChange::from).collect()
}

/// The changes a node holds for its network, and which members it has exchanged them with.
#[derive(Debug)]
pub(crate) struct NetworkNameStore {
    /// `<data_dir>/network-name.json`: the changes this node holds, with the network they're for.
    path: PathBuf,
    /// `<data_dir>/network-name-history.json`: the highest stamp this node gave a change it made,
    /// which leaving doesn't forget.
    history_path: PathBuf,
    /// This node, which stamps the changes it makes.
    this: NodeId,
    /// The network record, whose ID the kept change belongs to.
    network: Arc<NetworkStore>,
    kept: Mutex<Kept>,
    /// Woken when the change changes, so every member is exchanged with again.
    changed: Notify,
    /// Whether moving the saved name aside for a leave fails, as a test asks.
    #[cfg(test)]
    fail_removal: std::sync::atomic::AtomicBool,
    /// Whether putting the staged name back fails, as a test asks.
    #[cfg(test)]
    fail_unstage: std::sync::atomic::AtomicBool,
    /// How the next saves of the name and its history fail, as a test asks: see
    /// [`fail_next_saves`](NetworkNameStore::fail_next_saves).
    #[cfg(test)]
    faults: Mutex<std::collections::VecDeque<Option<Fault>>>,
}

#[derive(Debug, Default)]
struct Kept {
    /// The changes this node holds, none superseding another, under the network ID they were made
    /// for, or `None`.
    change: Option<(NetworkId, Vec<NameChange>)>,
    /// Which member was last exchanged with at which generation, in this run. Not saved: a node
    /// that starts again exchanges with every member.
    given: HashMap<NodeId, u64>,
    /// Counts the changes to the network's name in this run, made here or taken from a member.
    generation: u64,
    /// The highest stamp this node gave a change it made, in any network, as saved at
    /// `history_path`: what [`make_change`] stamps above.
    floor: u64,
    /// For each network this node changed the name of, what the last change it made there had
    /// seen, as saved at `history_path`: what [`make_change`] supersedes.
    history: BTreeMap<NetworkId, BTreeMap<NodeId, u64>>,
    /// Whether this node is leaving its network, so saves no change: see
    /// [`NetworkNameStore::commit_leave`].
    leaving: bool,
}

/// A leave [`NetworkNameStore::commit_leave`] saved: the members are told next.
#[derive(Debug)]
pub(crate) struct LeaveCommitted {
    /// This node's leave, recorded by this node.
    pub(crate) left: Change,
    /// The members to tell.
    pub(crate) members: Vec<EndpointAddr>,
    /// The error saving the record gave after it replaced the old one, and how putting the old
    /// one back failed: the record is saved without the network all the same.
    pub(crate) unrestored: Option<Box<(Error, Failed)>>,
}

/// Why [`NetworkNameStore::commit_leave`] saved no leave.
#[derive(Debug)]
pub(crate) enum LeaveFailed {
    /// This node is in no network, or is leaving it already.
    NotInNetwork,
    /// Saving failed, so this node is still in its network. Nothing changed, unless undoing what
    /// came before failed too, which [`Failed::leftovers`] says.
    Failed(Box<Failed>),
}

/// Why [`NetworkNameStore::set`] failed.
#[derive(Debug)]
pub(crate) enum SetFailed {
    /// This node is in no network, or is leaving it.
    NotInNetwork,
    /// Saving the change failed, and the network's name is unchanged. Nothing else changed,
    /// unless undoing what came before failed too, which [`Failed::leftovers`] says.
    Unsaved(Box<Failed>),
    /// Saving the change failed after it replaced the old one, as when syncing the folder fails:
    /// the name is changed all the same, as a restart reads it, and members learn it.
    Unfinished(Box<Error>),
}

/// What [`NetworkNameStore::merge`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Merged {
    /// It kept the changes, which changed what this node holds.
    Changed,
    /// It held them all already, or newer ones.
    Unchanged,
    /// It kept nothing: this node isn't in the network, or is leaving it, or the member that gave
    /// them is no longer a member by the join it gave them by.
    NotMember,
}

/// What a node does with a member's request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    /// Refuse it: the dialler isn't a member of the network it claims, or this node isn't in it.
    NotMember,
    /// Hang up without an answer: the dialler's change couldn't be kept, so the exchange isn't
    /// over.
    NotKept,
    /// Answer with these changes, none when it has no name.
    Answer(Vec<NameChange>),
}

/// The file holding the changes a node holds for its network, or that a leave staged: see
/// [`NetworkNameStore::commit_leave`].
///
/// Node IDs are written once each as hex text, and the file without spaces: a network whose
/// members each named it apart holds as many changes as members, each having seen every one of
/// them, so a few hundred members already take tens of megabytes.
#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    network: [u8; NetworkId::LEN],
    /// Every node ID the changes name, which the changes give by their place here.
    nodes: Vec<String>,
    changes: Vec<StoredChange>,
}

/// A [`NameChange`] as it is saved, its node IDs by their place in [`StoredFile::nodes`].
#[derive(Serialize, Deserialize)]
struct StoredChange {
    stamp: u64,
    clock: u64,
    by: usize,
    name: Option<String>,
    seen: Vec<(usize, u64)>,
}

/// What a [`StoredFile`] holds.
#[derive(Debug, PartialEq, Eq)]
struct Stored {
    network: NetworkId,
    changes: Vec<NameChange>,
}

/// The file holding the network and the network record's counter a leave staged the saved name
/// at: see [`NetworkNameStore::commit_leave`].
#[derive(Serialize, Deserialize)]
struct StagedAt {
    version: u32,
    network: [u8; NetworkId::LEN],
    counter: u64,
}

/// What a [`StagedAt`] holds.
struct Staged {
    network: NetworkId,
    counter: u64,
}

/// The file holding the highest stamp a node gave a change, and what the last one it made in each
/// network had seen: see
/// [`Config::network_name_history_path`](crate::Config::network_name_history_path).
#[derive(Serialize, Deserialize)]
struct StoredHistory {
    version: u32,
    floor: u64,
    networks: Vec<StoredSeen>,
}

/// What the last change a node made in `network` had seen.
#[derive(Serialize, Deserialize)]
struct StoredSeen {
    network: [u8; NetworkId::LEN],
    seen: Vec<([u8; 32], u64)>,
}

impl NetworkNameStore {
    /// The store for a node whose record is `network`: the changes the file at `path` holds, when
    /// they are for the network this node is in.
    pub(crate) fn open(
        path: PathBuf,
        history_path: PathBuf,
        this: NodeId,
        network: Arc<NetworkStore>,
    ) -> Self {
        let (leaving, staged_at) = (leaving_path(&path), staged_at_path(&path));
        for temp in [&path, &history_path, &leaving, &staged_at] {
            let _ = fs::remove_if_present(&temp_path(temp));
        }
        let forget_staged = || {
            let _ = fs::remove_if_present(&leaving);
            let _ = fs::remove_if_present(&staged_at);
        };
        let record = (network.network_id(), network.counter());
        let saved = read_stored(&path).filter(|stored| record.0 == Some(stored.network));
        let change = match (saved, read_staged_at(&staged_at), read_stored(&leaving)) {
            // A leave that stopped before it moved the file, or a save after a leave failed to
            // put the staged file back: the saved file is the newer.
            (Some(saved), _, _) => {
                forget_staged();
                Some(saved)
            }
            // A leave that stopped before the record was saved: see `commit_leave`. Should the
            // move fail, the changes are held all the same, and saved with the next change.
            (None, Some(at), Some(staged))
                if (record.0, record.1) == (Some(at.network), at.counter)
                    && staged.network == at.network =>
            {
                if std::fs::rename(&leaving, &path).is_ok() {
                    let _ = fs::remove_if_present(&staged_at);
                }
                Some(staged)
            }
            _ => {
                forget_staged();
                None
            }
        }
        .map(|stored| (stored.network, stored.changes));
        let held_own = change
            .iter()
            .flat_map(|(_, changes)| changes)
            .filter_map(|change| change.seen.get(&this).copied());
        let (floor, history) = read_history(&history_path).unwrap_or_default();
        let floor = held_own.fold(floor, u64::max);

        NetworkNameStore {
            path,
            history_path,
            this,
            network,
            kept: Mutex::new(Kept {
                change,
                floor,
                history,
                ..Kept::default()
            }),
            changed: Notify::new(),
            #[cfg(test)]
            fail_removal: Default::default(),
            #[cfg(test)]
            fail_unstage: Default::default(),
            #[cfg(test)]
            faults: Default::default(),
        }
    }

    /// This node's network's name, or `None` when it has none.
    ///
    /// Fails with [`Error::NotInNetwork`] when the node is in no network.
    pub(crate) fn current(&self) -> Result<Option<NetworkName>> {
        self.in_network()?;
        Ok(self.held().and_then(|change| change.name))
    }

    /// Give this node's network the name `name`, or clear its name with `None`, as a change that
    /// supersedes every change this node holds, and note it so every member is exchanged with
    /// again.
    ///
    /// The lock is held from reading what this node holds to keeping the change, the file written
    /// in between, so a change merged at the same time can't slip in under it.
    pub(crate) fn set(&self, name: Option<NetworkName>) -> std::result::Result<(), SetFailed> {
        let network = self.network.network_id().ok_or(SetFailed::NotInNetwork)?;
        self.set_for(network, name)
    }

    /// [`set`](Self::set) the name of `network`, the network this node was in when it was asked.
    ///
    /// Fails with [`Error::NotInNetwork`], changing nothing, when this node is no longer in it,
    /// checked under the lock: a request read before a leave and a join can go on after them, and
    /// must not name the network joined since, nor save its name under the old ID.
    fn set_for(
        &self,
        network: NetworkId,
        name: Option<NetworkName>,
    ) -> std::result::Result<(), SetFailed> {
        self.set_at(network, name, now_ms())
    }

    /// [`set_for`](Self::set_for), with this node's clock reading `now_ms`.
    fn set_at(
        &self,
        network: NetworkId,
        name: Option<NetworkName>,
        now_ms: u64,
    ) -> std::result::Result<(), SetFailed> {
        // This store's lock first, then the record's, as everywhere.
        let mut kept = self.lock();
        // A node that is leaving its network is as good as out of it.
        if kept.leaving {
            return Err(SetFailed::NotInNetwork);
        }
        let saved = self
            .network
            .while_member(network, None, || {
                self.make_and_save(&mut kept, network, name, now_ms)
            })
            .ok_or(SetFailed::NotInNetwork)?;
        drop(kept);
        // A change saved, even unsynced, is the name this node has now: its members learn it.
        if let Ok(()) | Err(SetFailed::Unfinished(_)) = saved {
            self.changed.notify_waiters();
        }

        saved
    }

    /// Make and save the change [`set_at`](Self::set_at) makes, keeping in `kept` what is saved.
    ///
    /// The history is saved first: a change saved without its stamp and what it had seen could,
    /// after a leave, be followed by one with the same stamp that sees less. Then the name. Should
    /// the name fail before it replaced the old one, the history is put back as it was, so
    /// nothing changed; should putting it back fail too, this node keeps the history that is
    /// saved, which only stamps its next change higher, and says so. Should the name fail after
    /// it replaced the old one, the new name is the one a restart reads, so this node holds it
    /// too, and says saving it didn't finish:
    ///
    /// ```text
    /// history  name               ->  saved, and held
    /// fails    -                  ->  the old history and name
    /// saved    fails before       ->  the old history, put back, and name
    /// saved    fails after        ->  the new history and name, unsynced
    /// ```
    fn make_and_save(
        &self,
        kept: &mut Kept,
        network: NetworkId,
        name: Option<NetworkName>,
        now_ms: u64,
    ) -> std::result::Result<(), SetFailed> {
        let unsaved = |failed: Failed| SetFailed::Unsaved(Box::new(failed));
        let before = kept.history.get(&network).cloned().unwrap_or_default();
        let change = make_change(
            kept.floor,
            &before,
            now_ms,
            &held_for(kept, network),
            self.this,
            name,
        );
        let stamp = change.stamp;
        let mut history = kept.history.clone();
        history.insert(network, change.seen.clone());

        let old_history = match std::fs::read(&self.history_path) {
            Ok(bytes) => Some(bytes),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(unsaved(Failed::new(err))),
        };
        match write_history(&self.history_path, stamp, &history, self.next_fault()) {
            // Where a restart reads it, synced or not.
            Ok(()) | Err(Unsaved::After(_)) => {}
            Err(Unsaved::Before(failed)) => return Err(unsaved(failed)),
        }

        let changes = vec![change];
        let unfinished = match self.save(network, &changes) {
            Ok(()) => None,
            Err(Unsaved::After(err)) => Some(err),
            Err(Unsaved::Before(mut failed)) => {
                let restored = match &old_history {
                    Some(bytes) => save_bytes(&self.history_path, bytes, self.next_fault()),
                    None => fs::remove_if_present(&self.history_path)
                        .map_err(|err| Unsaved::Before(Failed::new(err))),
                };
                if let Err(Unsaved::Before(restore)) = restored {
                    kept.floor = stamp;
                    kept.history = history;
                    failed.leftovers.push(format!(
                        "could not put {} back: {}. It keeps the stamp of a change that wasn't \
                         made, which only stamps the next change higher: nothing needs to be run",
                        self.history_path.display(),
                        restore.err
                    ));
                    failed.leftovers.extend(restore.leftovers);
                }
                return Err(unsaved(failed));
            }
        };

        kept.floor = stamp;
        kept.history = history;
        kept.change = Some((network, changes));
        kept.generation += 1;
        match unfinished {
            Some(err) => Err(SetFailed::Unfinished(Box::new(err))),
            None => Ok(()),
        }
    }

    /// Merge `incoming`, changes made for `network`, with the changes this node holds
    /// ([`merge_frontier`]), and note it when that changed them. What it did, or the error saving
    /// them gave, in which case nothing changed.
    ///
    /// `from` is the member that gave them, with the join it was a member by when it began the
    /// exchange, or `None` for changes no member gave. Nothing is kept when this node is no longer
    /// in `network`, or that member no longer a member by that join, so a change for a network
    /// this node left is never kept as the name of the one it is in now, nor one from a member
    /// removed while it waited.
    ///
    /// Comparing, saving and keeping happen under this store's lock, and the record's, so neither
    /// a membership nor what this node holds can change in between: two members that dial this
    /// node at once each bring a change, and without it the older could be saved, or kept, after
    /// the newer, and a member removed while its change waited behind a write would still have it
    /// kept.
    pub(crate) fn merge(
        &self,
        network: NetworkId,
        from: Option<(NodeId, Change)>,
        incoming: &[NameChange],
    ) -> Result<Merged> {
        let mut kept = self.lock();
        if kept.leaving {
            return Ok(Merged::NotMember);
        }
        let merged = self
            .network
            .while_member(network, from, || -> Result<Merged> {
                let held = held_for(&kept, network);
                let merged = merge_frontier(&held, incoming);
                if merged == held {
                    return Ok(Merged::Unchanged);
                }

                match self.save(network, &merged) {
                    // Where a restart reads it, so this node holds it too.
                    Ok(()) | Err(Unsaved::After(_)) => {}
                    Err(Unsaved::Before(failed)) => return Err(failed.err),
                }

                kept.change = Some((network, merged));
                kept.generation += 1;
                Ok(Merged::Changed)
            })
            .unwrap_or(Ok(Merged::NotMember))?;
        drop(kept);
        if merged == Merged::Changed {
            self.changed.notify_waiters();
        }

        Ok(merged)
    }

    /// Take `member`'s answer, `changes`, to an exchange this node started at `generation` with
    /// `member` a member of `network` by `join`: when this node is still in that network and the
    /// member still a member by that join, merge them, and note the member as exchanged with.
    /// `None` when the exchange isn't over, so the member is dialled again, or when either moved
    /// on, so nothing it gave is kept: a node removed while the exchange was in flight still
    /// thinks it is in the network, so it answers.
    pub(crate) fn take_answer(
        &self,
        member: NodeId,
        network: NetworkId,
        join: Change,
        generation: u64,
        changes: Vec<NameChange>,
    ) -> Option<()> {
        match self.merge(network, Some((member, join)), &changes) {
            // What was merged is newer than `generation`, so this member is exchanged with again
            // at the new one.
            Ok(Merged::Changed) => Some(()),
            Ok(Merged::Unchanged) => {
                self.mark_given(member, generation);
                Some(())
            }
            // Not kept, so not exchanged: the member is dialled again after a while, or, no
            // longer a member, not at all.
            Ok(Merged::NotMember) | Err(_) => None,
        }
    }

    /// What to give `member`, a member by `join` of `network`, in an exchange this node starts: the
    /// generation and the changes it holds for `network`. `None` when this node is no longer in
    /// `network`, or `member` no longer a member by `join`: a dial planned before a leave and a
    /// join can connect after them, and must not give the new network's name under the old ID.
    pub(crate) fn outgoing(
        &self,
        network: NetworkId,
        member: NodeId,
        join: Change,
    ) -> Option<(u64, Vec<NameChange>)> {
        let kept = self.lock();
        if self.network.network_id() != Some(network)
            || self.network.membership(member) != Some(join)
        {
            return None;
        }
        Some((kept.generation, held_for(&kept, network)))
    }

    /// Take `member`'s request, made as a member of `network` by `join`, the join it had when the
    /// request began, and giving `incoming`, the changes it holds: what to answer it. Refused when
    /// it isn't a member by that join any more, as when it was removed, or left and joined again,
    /// while its request was read.
    pub(crate) fn take_request(
        &self,
        network: NetworkId,
        member: NodeId,
        join: Change,
        incoming: Vec<NameChange>,
    ) -> Request {
        match self.merge(network, Some((member, join)), &incoming) {
            Ok(Merged::NotMember) => return Request::NotMember,
            Err(_) => return Request::NotKept,
            Ok(Merged::Changed | Merged::Unchanged) => {}
        }

        let mut kept = self.lock();
        // The node may have left, or the member been removed, since the change was merged.
        let held = self
            .network
            .while_member(network, Some((member, join)), || {
                let held = held_for(&kept, network);
                // The answer is only queued, and may never arrive, so it is no sign the member has
                // what it says. That the member gave the same changes is: then it is up to date.
                if merge_frontier(&[], &incoming) == held {
                    let generation = kept.generation;
                    let given = kept.given.entry(member).or_default();
                    *given = (*given).max(generation);
                }
                held
            });
        match held {
            Some(held) => Request::Answer(held),
            None => Request::NotMember,
        }
    }

    /// Save this node's leave, as the first step of `noos leave`: stage the saved name, then save
    /// the network record without the network ([`NetworkStore::commit_leave`]). From there it has
    /// left, even should it stop before [`finish_leave`](Self::finish_leave), and saves no change.
    /// It still shows the name meanwhile.
    ///
    /// Staging writes the network and the record's counter to `network-name.json.staged-at`, then
    /// moves `network-name.json`, as it is, to `network-name.json.leaving`. Both happen under the
    /// record's lock, right before the record is saved, so the counter staged is the one the
    /// record has until it is saved: a node that starts again with the record still in that
    /// network at that counter stopped before its leave was saved, and moves the name back
    /// ([`open`](Self::open)). Any other record, out of the network or in it again, which a join
    /// stamps above the leave, means the leave was saved, and the staged files are dropped:
    ///
    /// ```text
    /// record: network N, counter 7   ->  stage: N, 7   ->   save: no network, counter 8
    /// starts again with N, 7: stopped before the save, takes the name back
    /// starts again with none, or with N joined again at 9 or above: the leave was saved
    /// ```
    ///
    /// `network-name.json` moves before the leave is saved because nothing could take it back
    /// after: a node that left with it still there would read it back after joining the same
    /// network again and starting again, and give the forgotten name out again. So a file another
    /// process holds open fails the leave, changing nothing.
    ///
    /// Fails when staging or saving the record fails, undoing what it did: the name is moved back,
    /// as it was, and the files it made removed. What it couldn't undo is in
    /// [`Failed::leftovers`]; this node still holds the name meanwhile, and saves it again with
    /// the next change it makes or takes.
    pub(crate) fn commit_leave(&self) -> std::result::Result<LeaveCommitted, LeaveFailed> {
        let mut kept = self.lock();
        if kept.leaving {
            return Err(LeaveFailed::NotInNetwork);
        }

        let mut staged = false;
        let saved = self.network.commit_leave(|network, counter| {
            staged = self.stage(network, counter)?;
            Ok(())
        });
        match saved {
            Ok(LeaveSaved::Saved {
                left,
                members,
                unrestored,
            }) => {
                kept.leaving = true;
                Ok(LeaveCommitted {
                    left,
                    members,
                    unrestored,
                })
            }
            Ok(LeaveSaved::NotInNetwork) => Err(LeaveFailed::NotInNetwork),
            Err(mut failed) => {
                if staged {
                    failed.leftovers.extend(self.unstage());
                }
                Err(LeaveFailed::Failed(Box::new(failed)))
            }
        }
    }

    /// Stage the saved name for a leave of `network`, whose record's counter is `counter`: see
    /// [`commit_leave`](Self::commit_leave). Whether there was one to stage. Fails, undoing what it
    /// did, when either step fails.
    fn stage(&self, network: NetworkId, counter: u64) -> std::result::Result<bool, Failed> {
        let (leaving, staged_at) = (leaving_path(&self.path), staged_at_path(&self.path));
        match std::fs::symlink_metadata(&self.path) {
            Ok(_) => {}
            // No name saved, so none to forget.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(Failed::new(err)),
        }

        let at = StagedAt {
            version: FILE_VERSION,
            network: *network.as_bytes(),
            counter,
        };
        if let Err(unsaved) = save_json(&staged_at, &at, None) {
            let mut failed = match unsaved {
                Unsaved::Before(failed) => failed,
                Unsaved::After(err) => Failed::new(err),
            };
            // It may have got where it goes before syncing the folder failed.
            if let Err(err) = fs::remove_if_present(&staged_at) {
                failed.not_removed(&staged_at, err);
            }
            return Err(failed);
        }

        #[cfg(test)]
        let moved = if self.fail_removal.load(std::sync::atomic::Ordering::SeqCst) {
            Err(std::io::Error::other("the file is in use"))
        } else {
            std::fs::rename(&self.path, &leaving)
        };
        #[cfg(not(test))]
        let moved = std::fs::rename(&self.path, &leaving);
        if let Err(err) = moved {
            let mut failed = Failed::new(err);
            if let Err(err) = fs::remove_if_present(&staged_at) {
                failed.not_removed(&staged_at, err);
            }
            return Err(failed);
        }
        Ok(true)
    }

    /// Undo [`stage`](Self::stage): move the name back, then remove the network and counter it
    /// staged. What it couldn't undo, a line for each.
    ///
    /// Should the name not move back, the network and counter stay: a restart before the record's
    /// counter moves on takes the name back, as after a leave that stopped before it was saved.
    fn unstage(&self) -> Vec<String> {
        let (leaving, staged_at) = (leaving_path(&self.path), staged_at_path(&self.path));
        #[cfg(test)]
        let moved = if self.fail_unstage.load(std::sync::atomic::Ordering::SeqCst) {
            Err(std::io::Error::other("the folder is read-only"))
        } else {
            std::fs::rename(&leaving, &self.path)
        };
        #[cfg(not(test))]
        let moved = std::fs::rename(&leaving, &self.path);
        if let Err(err) = moved {
            return vec![format!(
                "could not move the network's name back from {}: {err}. This node still shows \
                 it, but may forget it if it starts again before the name changes, until a \
                 member gives it again",
                leaving.display()
            )];
        }
        match fs::remove_if_present(&staged_at) {
            Ok(()) => Vec::new(),
            Err(err) => vec![format!(
                "could not remove {}: {err}; remove it",
                staged_at.display()
            )],
        }
    }

    /// Finish leaving the network, once the members were told: forget the changes this node held
    /// for it, and everything kept about the exchange. The highest stamp it gave a change, and
    /// what its changes had seen, stay, so the changes it makes after joining again are stamped
    /// above the ones it forgot and supersede all they did. The staged files are removed; should
    /// that fail, they are never read back, since the record no longer has the counter they were
    /// staged at, and the next start removes them.
    pub(crate) fn finish_leave(&self) {
        let mut kept = self.lock();
        let _ = fs::remove_if_present(&leaving_path(&self.path));
        let _ = fs::remove_if_present(&staged_at_path(&self.path));
        kept.change = None;
        kept.given.clear();
        kept.leaving = false;
        drop(kept);
        self.changed.notify_waiters();
    }

    /// Leave the network, as `noos leave` does, without telling anyone.
    #[cfg(test)]
    pub(crate) fn leave(&self) -> std::result::Result<(), LeaveFailed> {
        self.commit_leave()?;
        self.network.finish_leave();
        self.finish_leave();
        Ok(())
    }

    /// Save `changes`, those this node holds for `network`. Files a leave staged and couldn't
    /// move back go once they are saved: see [`commit_leave`](Self::commit_leave).
    fn save(&self, network: NetworkId, changes: &[NameChange]) -> std::result::Result<(), Unsaved> {
        let saved = write_file(&self.path, network, changes, self.next_fault());
        if let Ok(()) | Err(Unsaved::After(_)) = saved {
            let _ = fs::remove_if_present(&leaving_path(&self.path));
            let _ = fs::remove_if_present(&staged_at_path(&self.path));
        }
        saved
    }

    /// How the next save of the name or its history fails, as a test asked: see
    /// [`fail_next_saves`](Self::fail_next_saves).
    fn next_fault(&self) -> Option<Fault> {
        #[cfg(test)]
        return self
            .faults
            .lock()
            .expect("faults lock")
            .pop_front()
            .flatten();
        #[cfg(not(test))]
        None
    }

    /// Make the next saves of the name and its history fail, one entry each, in order, `None` for
    /// one that doesn't.
    #[cfg(test)]
    pub(crate) fn fail_next_saves(&self, faults: &[Option<Fault>]) {
        self.faults
            .lock()
            .expect("faults lock")
            .extend(faults.iter().copied());
    }

    /// The change this node shows for the network it is in, if any: see [`shown`].
    fn held(&self) -> Option<NameChange> {
        let kept = self.lock();
        let (id, changes) = kept.change.as_ref()?;
        (self.network.network_id() == Some(*id))
            .then(|| shown(changes))
            .flatten()
    }

    pub(crate) fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Whether `member` has been exchanged with at `generation`.
    pub(crate) fn given(&self, member: NodeId, generation: u64) -> bool {
        self.lock().given.get(&member) == Some(&generation)
    }

    pub(crate) fn mark_given(&self, member: NodeId, generation: u64) {
        let mut kept = self.lock();
        let given = kept.given.entry(member).or_default();
        *given = (*given).max(generation);
    }

    /// The network this node is in, or [`Error::NotInNetwork`].
    fn in_network(&self) -> Result<NetworkId> {
        self.network.network_id().ok_or(Error::NotInNetwork)
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("network name store lock")
    }
}

/// `noos/netname/1`, both ways: it answers members that give it their network's name change,
/// and it is what gives this node's to its members.
#[derive(Debug, Clone)]
pub(crate) struct NetworkNameHandler {
    network: Arc<NetworkStore>,
    names: Arc<NetworkNameStore>,
    endpoint: Endpoint,
    /// The members `endpoint` has dialled: see [`key_exchange::connect`].
    dialled: Dialled,
}

impl NetworkNameHandler {
    pub(crate) fn new(
        network: Arc<NetworkStore>,
        names: Arc<NetworkNameStore>,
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

    /// Exchange the network's name with every member it hasn't exchanged the current one with,
    /// for as long as this node runs.
    pub(crate) async fn share(self) {
        let mut attempts: JoinSet<(NodeId, bool)> = JoinSet::new();
        let mut dialling: HashSet<NodeId> = HashSet::new();
        let mut not_before: HashMap<NodeId, Instant> = HashMap::new();

        loop {
            while let Some(done) = attempts.try_join_next() {
                match done {
                    Ok((member, exchanged)) => {
                        dialling.remove(&member);
                        if !exchanged {
                            not_before.insert(member, Instant::now() + RETRY);
                        }
                    }
                    Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
                    Err(_) => {}
                }
            }

            let members = self.network.members_with_joins();
            not_before.retain(|member, _| {
                members
                    .iter()
                    .any(|(addr, _)| NodeId::from(addr.id) == *member)
            });

            let now = Instant::now();
            let generation = self.names.generation();
            for (addr, join) in members {
                let member = NodeId::from(addr.id);
                let waiting = not_before.get(&member).is_some_and(|at| *at > now);
                if waiting || dialling.contains(&member) || self.names.given(member, generation) {
                    continue;
                }

                dialling.insert(member);
                let me = self.clone();
                attempts.spawn(async move {
                    let exchanged = me.exchange(addr, join).await.is_some();
                    (member, exchanged)
                });
            }

            // An exchange that ends is seen at the next tick, and a change to the name straight
            // away.
            tokio::select! {
                () = tokio::time::sleep(TICK) => (),
                () = self.names.changed.notified() => (),
            }
        }
    }

    /// Dial `member`, a member by `join`, and exchange the network's name with it. `None` when
    /// that didn't finish.
    async fn exchange(&self, member: EndpointAddr, join: Change) -> Option<()> {
        let network = self.network.network_id()?;

        let connect =
            key_exchange::connect(&self.endpoint, &self.dialled, member, NETWORK_NAME_ALPN);
        let connection = timeout(STEP_LIMIT, connect).await.ok()?.ok()?;
        let remote = NodeId::from(connection.remote_id());
        let done = async {
            let (mut send, mut recv) =
                timeout(STEP_LIMIT, connection.open_bi()).await.ok()?.ok()?;
            give(&self.names, &mut send, &mut recv, remote, network, join).await
        }
        .await;
        connection.close(CLOSE_DONE, b"done");

        done
    }

    /// The answerer's half of [the protocol](self#sharing-it), on `connection`.
    async fn answer(&self, connection: &Connection) -> Result<(), AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        let Ok(Ok((mut send, mut recv))) = timeout(STEP_LIMIT, connection.accept_bi()).await else {
            return Ok(());
        };
        match answer(&self.names, &mut send, &mut recv, remote)
            .await
            .map_err(AcceptError::from_err)?
        {
            Ended::Answered => send.finish()?,
            Ended::NotMember => connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON),
            // The dialler's changes weren't kept, so the exchange isn't over: no answer, so the
            // dialler tries again.
            Ended::NotKept => connection.close(CLOSE_DONE, b"not kept"),
        }

        Ok(())
    }
}

/// How the answerer ended an exchange.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    /// It sent its answer.
    Answered,
    /// It refused: the dialler isn't a member of the network it claims, or this node isn't in it.
    NotMember,
    /// It hung up without an answer: the dialler's changes couldn't be kept.
    NotKept,
}

/// The dialler's half of [the protocol](self#sharing-it), with `member`, a member of `network` by
/// `join`, over `send` and `recv`: it gives the changes `names` holds, then takes the answer.
/// `None` when that didn't finish.
async fn give<W, R>(
    names: &NetworkNameStore,
    send: &mut W,
    recv: &mut R,
    member: NodeId,
    network: NetworkId,
    join: Change,
) -> Option<()>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let (generation, changes) = names.outgoing(network, member, join)?;

    let head = NetworkNameMessage::NetworkName {
        network: *network.as_bytes(),
    };
    step(frame::send(send, &head)).await.ok()?;
    send_changes(send, &changes).await.ok()?;
    step(async { Ok(send.shutdown().await?) }).await.ok()?;

    let Some(NetworkNameMessage::Answer) = step(frame::recv(recv)).await.ok()? else {
        return None;
    };
    // An answer with a change that isn't one isn't an answer: the member is dialled again.
    let changes = recv_changes(recv).await.ok()??;
    names.take_answer(member, network, join, generation, changes)
}

/// The answerer's half of [the protocol](self#sharing-it), with `remote`, over `send` and `recv`:
/// it takes the changes the dialler gives, then answers with those `names` holds. The caller
/// finishes `send` once it answered.
async fn answer<W, R>(
    names: &NetworkNameStore,
    send: &mut W,
    recv: &mut R,
    remote: NodeId,
) -> Result<Ended>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let Some(NetworkNameMessage::NetworkName { network }) = step(frame::recv(recv)).await? else {
        return Ok(Ended::NotMember);
    };
    let network = NetworkId::from_bytes(network);
    // Refused before the changes are read, so a node that isn't a member can't make this one take
    // them in.
    let Some(join) = names
        .network
        .membership(remote)
        .filter(|_| names.network.network_id() == Some(network))
    else {
        return Ok(Ended::NotMember);
    };

    // A change that isn't one is nothing to keep, so the exchange isn't over.
    let Some(incoming) = recv_changes(recv).await? else {
        return Ok(Ended::NotKept);
    };
    let changes = match names.take_request(network, remote, join, incoming) {
        Request::NotMember => return Ok(Ended::NotMember),
        Request::NotKept => return Ok(Ended::NotKept),
        Request::Answer(changes) => changes,
    };

    step(frame::send(send, &NetworkNameMessage::Answer)).await?;
    send_changes(send, &changes).await?;
    Ok(Ended::Answered)
}

/// `fut`, one step of an exchange, or a timeout once it took [`STEP_LIMIT`].
async fn step<T>(fut: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    timeout(STEP_LIMIT, fut).await.map_err(|_| {
        Error::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the member took too long to exchange the network's name",
        ))
    })?
}

/// Send `changes`, every one of them, as the frames [`frames`] cuts them into, then
/// [`NetworkNameMessage::End`].
///
/// One change to a frame, and a change that had seen more nodes than [`SEEN_PER_FRAME`] over more
/// frames, since they can outgrow a frame and more: each holds, for every member, the newest
/// change of that member's it has seen. 700 members naming the network one after another, then
/// each naming it apart, leave 700 changes of 700 node IDs each, 18 MB. What a node holds is what
/// it gives, however large, so a joining node learns the name the network has.
async fn send_changes<W>(send: &mut W, changes: &[NameChange]) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    for message in frames(changes) {
        step(frame::send(send, &message)).await?;
    }
    step(frame::send(send, &NetworkNameMessage::End)).await
}

/// `changes` as the frames that carry them: each as a [`NetworkNameMessage::Change`], followed by
/// a [`NetworkNameMessage::Seen`] for every [`SEEN_PER_FRAME`] node IDs of what it had seen past
/// the first.
fn frames(changes: &[NameChange]) -> impl Iterator<Item = NetworkNameMessage> + '_ {
    changes.iter().flat_map(|change| {
        let mut wire = WireChange::from(change);
        let mut rest: Vec<NetworkNameMessage> = wire
            .seen
            .split_off(wire.seen.len().min(SEEN_PER_FRAME))
            .chunks(SEEN_PER_FRAME)
            .map(|seen| NetworkNameMessage::Seen(seen.to_vec()))
            .collect();
        rest.insert(0, NetworkNameMessage::Change(wire));
        rest
    })
}

/// Read what [`send_changes`] sent: the changes, none superseding another, or `None` when one of
/// them isn't a change.
async fn recv_changes<R>(recv: &mut R) -> Result<Option<Vec<NameChange>>>
where
    R: AsyncRead + Unpin,
{
    let mut reader = Reader::default();
    loop {
        match step(frame::recv(recv)).await? {
            Some(NetworkNameMessage::Change(wire)) => reader.start(wire),
            Some(NetworkNameMessage::Seen(seen)) => reader.more(seen)?,
            Some(NetworkNameMessage::End) => return Ok(reader.finish()),
            _ => return Err(invalid_data("expected a network name change")),
        }
    }
}

/// The changes a node reads in an exchange, as it reads them.
///
/// There is no limit on how many: a node gives every change it holds, and holding them all is how
/// every member ends with the same name. Only a member gives any, and a member can make another
/// hold more changes anyway, by making them, a frame never takes more than a frame, and what was
/// read is compacted every [`COMPACT_AFTER`] node IDs, the changes another one supersedes dropped,
/// so a node holds, while it reads, the changes it would keep and one batch more. Since a change
/// supersedes the earlier ones of its maker, that is at most a change for each member that made
/// one.
#[derive(Default)]
struct Reader {
    /// The node IDs read so far: see [`decode`].
    ids: HashMap<[u8; 32], Option<NodeId>>,
    /// The change whose node IDs are being read.
    current: Option<WireChange>,
    /// The changes read, compacted.
    read: Vec<NameChange>,
    /// The changes read since they were compacted, and the node IDs of what they had seen.
    pending: Vec<NameChange>,
    pending_seen: usize,
    /// Whether a change read isn't one.
    invalid: bool,
}

impl Reader {
    /// A change begins.
    fn start(&mut self, wire: WireChange) {
        self.close();
        self.current = Some(wire);
    }

    /// More of what the change being read had seen.
    fn more(&mut self, seen: Vec<([u8; 32], u64)>) -> Result<()> {
        let current = self
            .current
            .as_mut()
            .ok_or_else(|| invalid_data("node IDs of no network name change"))?;
        current.seen.extend(seen);
        Ok(())
    }

    /// The change being read is whole.
    fn close(&mut self) {
        let Some(wire) = self.current.take() else {
            return;
        };
        if self.invalid {
            return;
        }
        let Some(change) = decode(wire, &mut self.ids) else {
            self.invalid = true;
            return;
        };
        self.pending_seen += change.seen.len();
        self.pending.push(change);
        if self.pending_seen > COMPACT_AFTER {
            self.read = merge_frontier(&self.read, &std::mem::take(&mut self.pending));
            self.pending_seen = 0;
        }
    }

    /// The changes read, or `None` when one of them isn't a change.
    fn finish(mut self) -> Option<Vec<NameChange>> {
        self.close();
        (!self.invalid).then(|| merge_frontier(&self.read, &self.pending))
    }
}

/// An exchange that broke the protocol.
fn invalid_data(err: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
    Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

impl ProtocolHandler for NetworkNameHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        self.answer(&connection).await?;

        // Held until the dialler hangs up, which it does once it has the answer: closing first
        // is how an answer that was sent turns into one that never arrived.
        let _ = timeout(STEP_LIMIT, connection.closed()).await;

        Ok(())
    }
}

/// The changes `kept` holds for `network`, none when it holds none for it.
fn held_for(kept: &Kept, network: NetworkId) -> Vec<NameChange> {
    kept.change
        .as_ref()
        .filter(|(id, _)| *id == network)
        .map(|(_, changes)| changes.clone())
        .unwrap_or_default()
}

/// The clock, in milliseconds since the Unix epoch, or 0 when it is before it.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// What the file at `path` holds, or `None` when there is no file, it can't be read, or a change
/// in it isn't one.
fn read_stored(path: &Path) -> Option<Stored> {
    let bytes = std::fs::read(path).ok()?;
    let stored: StoredFile = serde_json::from_slice(&bytes).ok()?;
    if stored.version != FILE_VERSION {
        return None;
    }

    let nodes = stored
        .nodes
        .iter()
        .map(|text| text.parse::<NodeId>().ok())
        .collect::<Option<Vec<_>>>()?;
    let node = |index: usize| nodes.get(index).copied();
    let changes = stored
        .changes
        .into_iter()
        .map(|change| {
            let name = match change.name {
                Some(text) => Some(text.parse().ok()?),
                None => None,
            };
            let by = node(change.by)?;
            let seen = change
                .seen
                .iter()
                .map(|(index, stamp)| Some((node(*index)?, *stamp)))
                .collect::<Option<BTreeMap<_, _>>>()?;
            (seen.get(&by) == Some(&change.stamp)).then_some(NameChange {
                stamp: change.stamp,
                clock: change.clock,
                by,
                name,
                seen,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Stored {
        network: NetworkId::from_bytes(stored.network),
        changes,
    })
}

/// The changes and network the file at `path` holds: see [`read_stored`].
#[cfg(test)]
fn read_file(path: &Path) -> Option<(NetworkId, Vec<NameChange>)> {
    read_stored(path).map(|stored| (stored.network, stored.changes))
}

/// What the file at `path`, as [`NetworkNameStore::commit_leave`] staged it, holds, or `None` when
/// there is no file or it can't be read.
fn read_staged_at(path: &Path) -> Option<Staged> {
    let bytes = std::fs::read(path).ok()?;
    let at: StagedAt = serde_json::from_slice(&bytes).ok()?;
    (at.version == FILE_VERSION).then(|| Staged {
        network: NetworkId::from_bytes(at.network),
        counter: at.counter,
    })
}

/// Save `changes`, made for `network`, to `path`, failing as `fault` says: see [`save_json`].
fn write_file(
    path: &Path,
    network: NetworkId,
    changes: &[NameChange],
    fault: Option<Fault>,
) -> std::result::Result<(), Unsaved> {
    let mut places: HashMap<NodeId, usize> = HashMap::new();
    let mut nodes = Vec::new();
    let mut place = |node: NodeId| {
        *places.entry(node).or_insert_with(|| {
            nodes.push(node.to_string());
            nodes.len() - 1
        })
    };
    let changes = changes
        .iter()
        .map(|change| StoredChange {
            stamp: change.stamp,
            clock: change.clock,
            by: place(change.by),
            name: change.name.as_ref().map(NetworkName::to_string),
            seen: change
                .seen
                .iter()
                .map(|(node, stamp)| (place(*node), *stamp))
                .collect(),
        })
        .collect();
    let stored = StoredFile {
        version: FILE_VERSION,
        network: *network.as_bytes(),
        nodes,
        changes,
    };
    save_json(path, &stored, fault)
}

/// What this node's changes had seen, as saved at `path`: the highest stamp it gave one, and what
/// the last one in each network had seen. `None` when there is no file or it can't be read.
fn read_history(path: &Path) -> Option<History> {
    let text = std::fs::read_to_string(path).ok()?;
    let stored: StoredHistory = serde_json::from_str(&text).ok()?;
    if stored.version != HISTORY_VERSION {
        return None;
    }
    let mut networks = BTreeMap::new();
    for StoredSeen { network, seen } in stored.networks {
        let seen = seen
            .into_iter()
            .map(|(bytes, stamp)| {
                let node = EndpointId::from_bytes(&bytes).ok()?;
                Some((NodeId::from(node), stamp))
            })
            .collect::<Option<BTreeMap<_, _>>>()?;
        networks.insert(NetworkId::from_bytes(network), seen);
    }
    Some((stored.floor, networks))
}

/// Save `floor` and `networks` to `path`, failing as `fault` says: see [`read_history`] and
/// [`save_json`].
fn write_history(
    path: &Path,
    floor: u64,
    networks: &BTreeMap<NetworkId, BTreeMap<NodeId, u64>>,
    fault: Option<Fault>,
) -> std::result::Result<(), Unsaved> {
    let stored = StoredHistory {
        version: HISTORY_VERSION,
        floor,
        networks: networks
            .iter()
            .map(|(network, seen)| StoredSeen {
                network: *network.as_bytes(),
                seen: seen
                    .iter()
                    .map(|(node, stamp)| (*EndpointId::from(*node).as_bytes(), *stamp))
                    .collect(),
            })
            .collect(),
    };
    save_json(path, &stored, fault)
}

/// The highest stamp a node gave a change, and what the last one it made in each network had
/// seen.
type History = (u64, BTreeMap<NetworkId, BTreeMap<NodeId, u64>>);

/// Save `value` to `path` the way the other files are saved: see [`save_bytes`].
fn save_json(
    path: &Path,
    value: &impl Serialize,
    fault: Option<Fault>,
) -> std::result::Result<(), Unsaved> {
    let bytes = serde_json::to_vec(value).map_err(|err| {
        Unsaved::Before(Failed::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} could not be encoded: {err}", path.display()),
        )))
    })?;
    save_bytes(path, &bytes, fault)
}

/// Save `bytes` to `path`: a private temp file, synced, renamed over the old one, and the folder
/// synced. A failure before the rename leaves the old file, and removes the temp file, saying so
/// should that fail; a failure after leaves the new one where a reader looks. `fault`, which only
/// tests give, makes it fail as it says.
fn save_bytes(path: &Path, bytes: &[u8], fault: Option<Fault>) -> std::result::Result<(), Unsaved> {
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
        file.write_all(bytes)?;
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

/// Where a leave stages the network and counter it staged the saved changes at: see
/// [`NetworkNameStore::commit_leave`].
fn staged_at_path(path: &Path) -> PathBuf {
    path.with_extension("json.staged-at")
}

/// Where a leave stages the saved changes: see [`NetworkNameStore::commit_leave`].
fn leaving_path(path: &Path) -> PathBuf {
    path.with_extension("json.leaving")
}

/// The file a half-finished write leaves behind.
fn temp_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::membership::Entry;

    fn node(seed: u8) -> NodeId {
        NodeId::from(SecretKey::from_bytes(&[seed; 32]).public())
    }

    /// Two node IDs, the lesser first.
    fn ordered_nodes() -> (NodeId, NodeId) {
        let (a, b) = (node(1), node(2));
        if a < b { (a, b) } else { (b, a) }
    }

    fn change(stamp: u64, by: NodeId, name: Option<&str>) -> NameChange {
        NameChange {
            stamp,
            clock: stamp,
            by,
            // Made directly, so these tests are of the merge alone, not of reading a name.
            name: name.map(|name| NetworkName(name.to_owned())),
            // Made apart from every other change but its maker's earlier ones.
            seen: BTreeMap::from([(by, stamp)]),
        }
    }

    /// Of two changes made apart, the later one wins, whichever node made it and whichever side
    /// it is on.
    #[test]
    fn the_change_with_the_higher_stamp_wins() {
        let (low, high) = ordered_nodes();
        let earlier = change(1_000, high, Some("alpha"));
        let later = change(1_001, low, Some("beta"));

        assert_eq!(earlier.clone().newer(later.clone()), later);
        assert_eq!(later.clone().newer(earlier), later);
    }

    /// A clear made later wins over a name set earlier, and a name set later over a clear.
    #[test]
    fn a_clear_is_a_change_like_any_other() {
        let (low, high) = ordered_nodes();
        let set = change(5, high, Some("alpha"));
        let cleared = change(6, low, None);

        assert_eq!(set.clone().newer(cleared.clone()), cleared);
        assert_eq!(cleared.clone().newer(set.clone()), cleared);

        let set_again = change(7, high, Some("gamma"));
        assert_eq!(cleared.clone().newer(set_again.clone()), set_again);
        assert_eq!(set_again.clone().newer(cleared), set_again);
    }

    /// Of changes made at the same time, the one from the greater node ID wins, whichever side it
    /// is on, and whatever the names are.
    #[test]
    fn of_changes_with_the_same_stamp_the_greater_node_id_wins() {
        let (low, high) = ordered_nodes();

        for (by_low, by_high) in [
            (
                change(42, low, Some("zulu")),
                change(42, high, Some("alpha")),
            ),
            (change(42, low, Some("alpha")), change(42, high, None)),
            (change(42, low, None), change(42, high, Some("alpha"))),
        ] {
            assert_eq!(
                by_low.clone().newer(by_high.clone()),
                by_high,
                "{by_low:?} against {by_high:?}"
            );
            assert_eq!(
                by_high.clone().newer(by_low.clone()),
                by_high,
                "{by_high:?} against {by_low:?}"
            );
        }
    }

    /// Merging a change with itself gives it back.
    #[test]
    fn a_change_against_itself_is_itself() {
        let (low, _) = ordered_nodes();
        let one = change(9, low, Some("alpha"));

        assert_eq!(one.clone().newer(one.clone()), one);
    }

    /// A store for `this`, in a network, saving its change in `dir`, at `path` there.
    fn store_in_network(dir: &Path, path: PathBuf, this: NodeId) -> NetworkNameStore {
        let network =
            Arc::new(NetworkStore::open(dir.join("network.json"), this).expect("open a record"));
        let member = node(MEMBER);
        network
            .record_join(
                NetworkId::generate(),
                1,
                &[Entry::joined(EndpointAddr::new(member.into()), 1, this)],
            )
            .expect("a network with a member");
        let history_path = path.with_file_name("network-name-history.json");
        NetworkNameStore::open(path, history_path, this, network)
    }

    /// Changes that reach a node at once, as they do when several members dial it together, all
    /// end in the newest of them, in memory and on disk, and none of them fails to be saved.
    #[test]
    fn changes_merged_at_once_end_in_the_newest() {
        const AT_ONCE: u64 = 16;
        let (low, high) = ordered_nodes();

        for round in 0..20 {
            let dir = tempfile::TempDir::new().expect("a temp dir");
            let path = dir.path().join("network-name.json");
            let store = store_in_network(dir.path(), path.clone(), low);
            let network = store.network.network_id().expect("in a network");
            let changes: Vec<NameChange> = (1..=AT_ONCE)
                .map(|stamp| change(stamp, high, Some(&format!("name-{stamp}"))))
                .collect();
            let barrier = std::sync::Barrier::new(changes.len());

            std::thread::scope(|scope| {
                for incoming in &changes {
                    let (store, barrier) = (&store, &barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        store
                            .merge(network, None, std::slice::from_ref(incoming))
                            .expect("a change merged at once with others is saved");
                    });
                }
            });

            let newest = changes.last().cloned();
            assert_eq!(store.held(), newest, "round {round}: in memory");
            assert_eq!(
                read_file(&path).and_then(|(_, changes)| shown(&changes)),
                newest,
                "round {round}: on disk"
            );
        }
    }

    /// The member every store [`store_in_network`] makes lists.
    const MEMBER: u8 = 7;

    /// A member that answers with a change after it was removed, which it doesn't know yet, has
    /// its change dropped: not kept, not saved, and the member not counted as exchanged with.
    #[test]
    fn a_change_from_a_node_no_longer_a_member_is_not_kept() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let path = dir.path().join("network-name.json");
        let store = store_in_network(dir.path(), path.clone(), low);
        let member = node(MEMBER);
        let join = store.network.membership(member).expect("a member");
        let generation = store.generation();

        // Removed while the exchange is in flight.
        store.network.remove(member).expect("remove the member");
        let network = store.network.network_id().expect("in a network");
        let answered = store.take_answer(
            member,
            network,
            join,
            generation,
            vec![change(5, member, Some("alpha"))],
        );

        assert_eq!(answered, None, "the exchange isn't over");
        assert_eq!(store.held(), None, "in memory");
        assert_eq!(read_file(&path), None, "on disk");
        assert!(!store.given(member, generation), "not exchanged with");
    }

    /// A member that answers by the join it was dialled for has its newer change kept.
    #[test]
    fn a_change_from_a_member_is_kept() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let path = dir.path().join("network-name.json");
        let store = store_in_network(dir.path(), path.clone(), low);
        let member = node(MEMBER);
        let join = store.network.membership(member).expect("a member");
        let answer = change(5, member, Some("alpha"));

        let network = store.network.network_id().expect("in a network");
        let answered = store.take_answer(
            member,
            network,
            join,
            store.generation(),
            vec![answer.clone()],
        );

        assert_eq!(answered, Some(()));
        assert_eq!(store.held(), Some(answer.clone()), "in memory");
        assert_eq!(
            read_file(&path).and_then(|(_, changes)| shown(&changes)),
            Some(answer),
            "on disk"
        );
    }

    /// A change that can't be saved is reported, and leaves the node holding what it held, at the
    /// same generation, so no member is counted as having exchanged it.
    #[test]
    fn a_change_that_cannot_be_saved_changes_nothing() {
        let (low, high) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let not_a_folder = dir.path().join("not-a-folder");
        std::fs::write(&not_a_folder, b"").expect("a file where the folder would be");
        let store = store_in_network(dir.path(), not_a_folder.join("network-name.json"), low);

        let network = store.network.network_id().expect("in a network");
        assert!(
            store
                .merge(network, None, &[change(5, high, Some("alpha"))])
                .is_err(),
            "the change couldn't be saved"
        );
        assert_eq!(store.held(), None);
        assert_eq!(store.generation(), 0);
    }

    /// Two members that saw the same stamp from a clock ahead of theirs make changes apart: the
    /// one whose clock read later wins, though the other has the greater node ID. Both changes
    /// get the same stamp, one above what they saw, so the stamp alone can't tell them apart.
    #[test]
    fn changes_made_apart_behind_a_stamp_seen_go_by_their_makers_clocks() {
        let (low, high) = ordered_nodes();
        let seen = [made(
            5_000,
            &[],
            node(3),
            Some(NetworkName("seen".to_owned())),
        )];
        let earlier = made(3_000, &seen, high, Some(NetworkName("early".to_owned())));
        let later = made(4_000, &seen, low, Some(NetworkName("late".to_owned())));

        assert_eq!(earlier.clone().newer(later.clone()), later);
        assert_eq!(later.clone().newer(earlier), later);
    }

    /// A change made after seeing another wins over it, even when its maker's clock is behind.
    #[test]
    fn a_change_made_after_seeing_another_wins_with_its_clock_behind() {
        let (low, high) = ordered_nodes();
        let first = made(5_000, &[], high, Some(NetworkName("first".to_owned())));
        let after = made(1_000, std::slice::from_ref(&first), low, None);

        assert_eq!(first.clone().newer(after.clone()), after);
        assert_eq!(after.clone().newer(first), after);
    }

    /// The change `by` makes, never having made one before: see [`make_change`].
    fn made(now_ms: u64, held: &[NameChange], by: NodeId, name: Option<NetworkName>) -> NameChange {
        make_change(0, &BTreeMap::new(), now_ms, held, by, name)
    }

    fn named(text: &str) -> Option<NetworkName> {
        Some(NetworkName(text.to_owned()))
    }

    /// While apart, and with their clocks behind a stamp both saw, one member changes the name
    /// twice and the other once, later than both by its clock: the later change wins, though the
    /// member that changed it twice has the greater node ID, in whichever order they arrive.
    #[test]
    fn more_changes_made_apart_still_lose_to_a_later_clock() {
        let (low, high) = ordered_nodes();
        let seen = made(5_000, &[], node(3), named("seen"));
        let first = made(3_000, std::slice::from_ref(&seen), high, named("first"));
        let second = made(3_100, std::slice::from_ref(&first), high, named("second"));
        let cleared = made(4_000, std::slice::from_ref(&seen), low, None);

        for (held, incoming) in [
            (vec![second.clone()], vec![cleared.clone()]),
            (vec![cleared.clone()], vec![second.clone()]),
            (vec![first.clone()], vec![second.clone(), cleared.clone()]),
        ] {
            let merged = merge_frontier(&held, &incoming);
            assert_eq!(
                shown(&merged),
                Some(cleared.clone()),
                "{held:?} took {incoming:?}"
            );
        }
    }

    /// Changes made apart at the same clock go to the greater node ID, however many changes each
    /// member made before.
    #[test]
    fn changes_made_apart_at_one_clock_go_to_the_greater_node_id_whatever_the_counts() {
        let (low, high) = ordered_nodes();
        let seen = made(5_000, &[], node(3), named("seen"));

        for (many, one) in [(low, high), (high, low)] {
            let first = made(2_900, std::slice::from_ref(&seen), many, named("first"));
            let second = made(3_000, std::slice::from_ref(&first), many, named("second"));
            let only = made(3_000, std::slice::from_ref(&seen), one, named("only"));
            let greater = if second.by == high {
                second.clone()
            } else {
                only.clone()
            };

            for (held, incoming) in [
                (vec![second.clone()], vec![only.clone()]),
                (vec![only.clone()], vec![second.clone()]),
            ] {
                let merged = merge_frontier(&held, &incoming);
                assert_eq!(
                    shown(&merged),
                    Some(greater.clone()),
                    "{held:?} took {incoming:?}"
                );
            }
        }
    }

    /// B changes the name after seeing A's change, with its clock behind A's; C changes it apart
    /// from both, by a clock between theirs. B supersedes A, C goes by its clock against B, and
    /// every order the three arrive in ends the same: C.
    #[test]
    fn changes_taken_in_any_order_end_the_same() {
        let a = made(5_000, &[], node(1), named("a"));
        let b = made(1_000, std::slice::from_ref(&a), node(2), named("b"));
        let c = made(3_000, &[], node(3), named("c"));

        let orders = [
            [&a, &b, &c],
            [&a, &c, &b],
            [&b, &a, &c],
            [&b, &c, &a],
            [&c, &a, &b],
            [&c, &b, &a],
        ];
        let mut ends = Vec::new();
        for order in orders {
            let held = order.iter().fold(Vec::new(), |held, change| {
                merge_frontier(&held, std::slice::from_ref(*change))
            });
            assert_eq!(shown(&held), Some(c.clone()), "{order:?}");
            ends.push(held);
        }
        assert!(ends.windows(2).all(|pair| pair[0] == pair[1]), "{ends:?}");
    }

    /// A local request to name the network, asked while the node was in one network, that only
    /// goes on after it left and joined another, which has its own name, changes nothing: not
    /// the name it shows, and not what it saved.
    #[test]
    fn a_name_asked_for_a_network_left_since_changes_nothing() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let path = dir.path().join("network-name.json");
        let store = store_in_network(dir.path(), path.clone(), low);
        let old = store.network.network_id().expect("in a network");

        let next = NetworkId::generate();
        switch_network(&store, next);
        store.set(named("beta")).expect("name the new network");

        assert!(store.set_for(old, named("alpha")).is_err(), "refused");
        assert_eq!(store.current().expect("in a network"), named("beta"));
        let saved = read_file(&path).expect("saved");
        assert_eq!(saved.0, next, "saved for the new network");
        assert_eq!(
            shown(&saved.1).and_then(|change| change.name),
            named("beta"),
            "with its name"
        );
    }

    /// `store`'s node leaves its network and joins another, `next`, listing the member
    /// [`store_in_network`] lists by the same join as before, as a slow dial could find it.
    fn switch_network(store: &NetworkNameStore, next: NetworkId) {
        store.leave().expect("leave");
        store
            .network
            .record_join(
                next,
                1,
                &[Entry::joined(
                    EndpointAddr::new(node(MEMBER).into()),
                    1,
                    store.this,
                )],
            )
            .expect("join another network");
    }

    /// A dial planned in one network that connects after the node left it and joined another
    /// gives nothing: not the new network's name under the old network's ID. The member is listed
    /// in the new network by the same join, so it is the network that has to tell them apart.
    #[test]
    fn a_dial_that_spans_a_network_switch_gives_nothing() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        let member = node(MEMBER);
        let old = store.network.network_id().expect("in a network");
        let join = store.network.membership(member).expect("a member");

        let next = NetworkId::generate();
        switch_network(&store, next);
        store
            .set(Some(NetworkName("beta".to_owned())))
            .expect("name the new network");
        assert_eq!(
            store.network.membership(member),
            Some(join),
            "the same join"
        );

        assert_eq!(store.outgoing(old, member, join), None, "nothing to give");
        let generation = store.generation();
        assert_eq!(
            store.take_answer(
                member,
                old,
                join,
                generation,
                vec![change(u64::MAX, member, Some("alpha"))]
            ),
            None,
            "an answer about the old network isn't kept"
        );
        assert_eq!(
            store.held().and_then(|change| change.name),
            Some(NetworkName("beta".to_owned()))
        );
        assert!(
            store.outgoing(next, member, join).is_some(),
            "the new network"
        );
    }

    /// A request about a network the node has left since is refused, though the dialler is a
    /// member of the one it is in now by the same join, and what it gave isn't kept.
    #[test]
    fn a_request_about_a_network_left_since_is_refused() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        let member = node(MEMBER);
        let old = store.network.network_id().expect("in a network");

        switch_network(&store, NetworkId::generate());
        let request = store.take_request(
            old,
            member,
            join_of(&store, member),
            vec![change(5, member, Some("alpha"))],
        );

        assert_eq!(request, Request::NotMember);
        assert_eq!(store.held(), None);
    }

    /// Answering a member counts it as having the change only when it gave that change itself:
    /// the answer is only queued, and may never arrive.
    #[test]
    fn an_answer_counts_the_member_only_when_it_gave_the_same_change() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        let member = node(MEMBER);
        let network = store.network.network_id().expect("in a network");
        store
            .set(Some(NetworkName("alpha".to_owned())))
            .expect("name it");
        let held = holding(&store);

        let request = store.take_request(network, member, join_of(&store, member), Vec::new());
        assert_eq!(request, Request::Answer(held.clone()));
        assert!(
            !store.given(member, store.generation()),
            "an answer it may not get"
        );

        let request = store.take_request(network, member, join_of(&store, member), held.clone());
        assert_eq!(request, Request::Answer(held));
        assert!(store.given(member, store.generation()), "it has it");
    }

    /// The join by which `store`'s node lists `member`.
    fn join_of(store: &NetworkNameStore, member: NodeId) -> Change {
        store.network.membership(member).expect("a member")
    }

    /// The changes `store` holds for the network it is in.
    fn holding(store: &NetworkNameStore) -> Vec<NameChange> {
        let network = store.network.network_id().expect("in a network");
        held_for(&store.lock(), network)
    }

    /// Two stores in one network, each listing the other: `A`'s and `B`'s.
    fn two_members(dir: &Path) -> (NetworkNameStore, NetworkNameStore) {
        let (a, b) = ordered_nodes();
        let network = NetworkId::generate();
        let open = |this: NodeId, other: NodeId, name: &str| {
            let record = Arc::new(
                NetworkStore::open(dir.join(format!("{name}-network.json")), this)
                    .expect("open a record"),
            );
            record
                .record_join(
                    network,
                    1,
                    &[Entry::joined(EndpointAddr::new(other.into()), 1, this)],
                )
                .expect("a network with the other member");
            NetworkNameStore::open(
                dir.join(format!("{name}-network-name.json")),
                dir.join(format!("{name}-network-name-history.json")),
                this,
                record,
            )
        };
        (open(a, b, "a"), open(b, a, "b"))
    }

    /// A and B dial each other at once. A answers B's request, made before B named the network;
    /// B names it, then answers A's request, and that answer is lost. Neither may count the
    /// other as up to date, or neither dials again and A never learns the name: B dials A, and
    /// both end with it.
    #[test]
    fn overlapping_exchanges_with_a_lost_answer_still_end_in_the_name() {
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let (a, b) = two_members(dir.path());
        let network = a.network.network_id().expect("in a network");

        // A answers B's request, which gave no name.
        assert_eq!(
            a.take_request(network, b.this, join_of(&a, b.this), Vec::new()),
            Request::Answer(Vec::new())
        );

        // B names the network, then answers A's request, which gave no name; the answer is lost.
        b.set(Some(NetworkName("alpha".to_owned())))
            .expect("name it");
        let named = holding(&b);
        assert_eq!(
            b.take_request(network, a.this, join_of(&b, a.this), Vec::new()),
            Request::Answer(named.clone())
        );

        assert!(
            !b.given(a.this, b.generation()),
            "B dials A again: A may not have the name"
        );

        // B's exchange with A.
        let join = b.network.membership(a.this).expect("A is a member");
        let (generation, given) = b.outgoing(network, a.this, join).expect("in the network");
        assert_eq!(given, named);
        let Request::Answer(answer) = a.take_request(network, b.this, join_of(&a, b.this), given)
        else {
            panic!("A answers");
        };
        assert_eq!(
            b.take_answer(a.this, network, join, generation, answer),
            Some(())
        );

        assert_eq!(holding(&a), named, "A has the name");
        assert!(b.given(a.this, b.generation()), "B is done with A");
        assert!(a.given(b.this, a.generation()), "A is done with B");
    }

    /// A stamp is the clock, unless the node has seen a stamp at or past it: then one more than
    /// the newest it has seen, so a change made after seeing another wins over it.
    #[test]
    fn a_stamp_is_the_clock_kept_above_every_stamp_seen() {
        assert_eq!(next_stamp(1_000, 0), 1_000, "nothing seen");
        assert_eq!(next_stamp(1_000, 999), 1_000, "the clock is ahead");
        assert_eq!(next_stamp(1_000, 1_000), 1_001, "the clock is level");
        assert_eq!(next_stamp(1_000, 5_000), 5_001, "the clock is behind");
    }

    /// `store` as its node finds it when it starts again.
    fn restarted(store: NetworkNameStore) -> NetworkNameStore {
        NetworkNameStore::open(
            store.path.clone(),
            store.history_path.clone(),
            store.this,
            Arc::clone(&store.network),
        )
    }

    /// A, its clock ahead, names the network at 5000, and B takes it. A leaves, starts again,
    /// and joins the network again through another member, its clock now right. While apart,
    /// B clears the name at 3000, and A names it at 4000 before it learned anything. Neither saw
    /// the other's change, so A's, made later by its clock, wins everywhere: that A once made a
    /// change at 5000 that B saw doesn't make B's clear supersede the one A made after joining.
    #[test]
    fn a_change_made_after_leaving_and_joining_again_goes_by_its_clock() {
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let (a, b) = two_members(dir.path());
        let network = a.network.network_id().expect("in a network");

        a.set_at(network, named("fast"), 5_000).expect("A names it");
        b.merge(network, None, &holding(&a)).expect("B takes it");

        a.leave().expect("A leaves");
        let a = restarted(a);
        a.network
            .record_join(
                network,
                2,
                &[Entry::joined(EndpointAddr::new(b.this.into()), 2, a.this)],
            )
            .expect("A joins again");
        assert_eq!(a.current().expect("in a network"), None, "A forgot it");

        b.set_at(network, None, 3_000).expect("B clears it");
        a.set_at(network, named("later"), 4_000)
            .expect("A names it again");

        b.merge(network, None, &holding(&a)).expect("B takes A's");
        a.merge(network, None, &holding(&b)).expect("A takes B's");
        assert_eq!(b.current().expect("in a network"), named("later"), "B");
        assert_eq!(a.current().expect("in a network"), named("later"), "A");
    }

    /// The changes a network ends with when 50 members named it one after another, then 42 of
    /// them named it apart from each other: 42 changes, each having seen all 50 members, more
    /// than one frame holds.
    fn many_changes() -> Vec<NameChange> {
        const MEMBERS: u8 = 50;
        const APART: u8 = 42;
        // Clocks as they read today, so their stamps take as many bytes as they do.
        const NOW: u64 = 1_800_000_000_000;

        let makers: Vec<NodeId> = (0..MEMBERS).map(|seed| node(100 + seed)).collect();
        let mut last = Vec::new();
        for (at, maker) in (NOW..).zip(&makers) {
            last = vec![made(at, &last, *maker, named("one-after-another"))];
        }
        let changes: Vec<NameChange> = (NOW + 1_000..)
            .zip(&makers[..usize::from(APART)])
            .map(|(at, maker)| made(at, &last, *maker, named(&format!("apart-{at}"))))
            .collect();

        let bytes = postcard::to_allocvec(&to_wire(&changes)).expect("encode");
        assert!(bytes.len() > frame::MAX_PAYLOAD, "more than one frame");
        changes
    }

    /// One exchange, `dialler` giving to `answerer` and taking its answer, over in-memory streams.
    async fn exchange_between(dialler: &NetworkNameStore, answerer: &NetworkNameStore) {
        let network = dialler.network.network_id().expect("in a network");
        let join = dialler
            .network
            .membership(answerer.this)
            .expect("the answerer is a member");
        let (mut request_tx, mut request_rx) = tokio::io::duplex(16 * 1024);
        let (mut answer_tx, mut answer_rx) = tokio::io::duplex(16 * 1024);

        let (given, answered) = tokio::join!(
            give(
                dialler,
                &mut request_tx,
                &mut answer_rx,
                answerer.this,
                network,
                join
            ),
            async {
                let answered = answer(answerer, &mut answer_tx, &mut request_rx, dialler.this)
                    .await
                    .expect("answered");
                answer_tx.shutdown().await.expect("finish the answer");
                answered
            },
        );

        assert_eq!(answered, Ended::Answered);
        assert_eq!(given, Some(()), "the exchange finished");
    }

    /// A node that joins a network whose member holds more changes than one frame takes learns
    /// the name the network shows, whether it dials the member or the member dials it.
    #[tokio::test]
    async fn a_joining_node_learns_the_name_from_more_than_one_frame_of_changes() {
        let changes = many_changes();
        let winner = shown(&merge_frontier(&[], &changes)).and_then(|change| change.name);
        assert!(winner.is_some());

        for joining_dials in [true, false] {
            let dir = tempfile::TempDir::new().expect("a temp dir");
            let (member, joining) = two_members(dir.path());
            let network = member.network.network_id().expect("in a network");
            member
                .merge(network, None, &changes)
                .expect("the member holds them");

            if joining_dials {
                exchange_between(&joining, &member).await;
            } else {
                exchange_between(&member, &joining).await;
            }

            assert_eq!(
                joining.current().expect("in a network"),
                winner,
                "the joining node dials: {joining_dials}"
            );
            assert_eq!(holding(&joining), holding(&member), "the same changes");
        }
    }

    /// C names the network "old" at 5000; A takes it, and clears the name at 3000. A leaves,
    /// starts again, joins the network again, and names it "new" at 4000 before it learned
    /// anything. A made "new" after seeing "old", so "new" supersedes it as the clear did, and
    /// every order the three reach a member in ends in "new": a copy of "old" that arrives last
    /// doesn't bring back a name A cleared.
    #[test]
    fn changes_made_across_a_rejoin_end_the_same_in_any_order() {
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let (a, b) = two_members(dir.path());
        let network = a.network.network_id().expect("in a network");

        let old = made(5_000, &[], node(3), named("old"));
        a.merge(network, None, std::slice::from_ref(&old))
            .expect("A takes C's");
        a.set_at(network, None, 3_000).expect("A clears it");
        let clear = holding(&a).remove(0);

        a.leave().expect("A leaves");
        let a = restarted(a);
        a.network
            .record_join(
                network,
                2,
                &[Entry::joined(EndpointAddr::new(b.this.into()), 2, a.this)],
            )
            .expect("A joins again");
        a.set_at(network, named("new"), 4_000)
            .expect("A names it again");
        let new = holding(&a).remove(0);

        let orders = [
            [&old, &clear, &new],
            [&old, &new, &clear],
            [&clear, &old, &new],
            [&clear, &new, &old],
            [&new, &old, &clear],
            [&new, &clear, &old],
        ];
        let mut ends = Vec::new();
        for order in orders {
            let held = order.iter().fold(Vec::new(), |held, change| {
                merge_frontier(&held, std::slice::from_ref(*change))
            });
            assert_eq!(
                shown(&held).and_then(|change| change.name),
                named("new"),
                "{order:?}"
            );
            ends.push(held);
        }
        assert!(ends.windows(2).all(|pair| pair[0] == pair[1]), "{ends:?}");
    }

    /// A leave that can't remove the saved name, as when another process holds the file open,
    /// fails and leaves the node in its network with its name. Once the file can go, the node
    /// leaves, and joining the same network again and starting again doesn't bring the name back.
    #[test]
    fn a_leave_that_cannot_forget_the_name_fails_and_changes_nothing() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        let network = store.network.network_id().expect("in a network");
        store.set(named("alpha")).expect("name it");

        let before = files_in(dir.path());
        store
            .fail_removal
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(store.leave().is_err(), "the leave fails");
        assert_eq!(
            files_in(dir.path()),
            before,
            "every file as it was, and no other"
        );
        assert_eq!(store.network.network_id(), Some(network), "still in it");
        assert_eq!(store.current().expect("in a network"), named("alpha"));

        store
            .fail_removal
            .store(false, std::sync::atomic::Ordering::SeqCst);
        store.leave().expect("leave");
        store
            .network
            .record_join(
                network,
                2,
                &[Entry::joined(
                    EndpointAddr::new(node(MEMBER).into()),
                    2,
                    store.this,
                )],
            )
            .expect("join it again");
        let store = restarted(store);
        assert_eq!(store.current().expect("in a network"), None, "forgotten");
    }

    /// A member's request and answer that wait for the store while another change is saved,
    /// and the member removed meanwhile, are not kept once they get it.
    #[test]
    fn a_change_from_a_member_removed_while_it_waits_is_not_kept() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let path = dir.path().join("network-name.json");
        let store = store_in_network(dir.path(), path.clone(), low);
        let member = node(MEMBER);
        let join = join_of(&store, member);
        let network = store.network.network_id().expect("in a network");
        let generation = store.generation();

        let busy = store.lock();
        std::thread::scope(|scope| {
            let request = scope.spawn(|| {
                store.take_request(
                    network,
                    member,
                    join,
                    vec![change(5, member, named_str("alpha"))],
                )
            });
            let answer = scope.spawn(|| {
                store.take_answer(
                    member,
                    network,
                    join,
                    generation,
                    vec![change(6, member, named_str("beta"))],
                )
            });
            std::thread::sleep(Duration::from_millis(200));
            store.network.remove(member).expect("remove the member");
            drop(busy);

            assert_eq!(request.join().expect("the request"), Request::NotMember);
            assert_eq!(answer.join().expect("the answer"), None);
        });

        assert_eq!(store.held(), None, "in memory");
        assert_eq!(read_file(&path), None, "on disk");
    }

    fn named_str(text: &str) -> Option<&str> {
        Some(text)
    }

    /// A member that leaves and joins again while this node reads its request, which takes more
    /// than one frame, is refused: the request was made by the join it had when it began.
    #[tokio::test]
    async fn a_request_whose_member_joins_again_while_it_is_read_is_refused() {
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let (a, b) = two_members(dir.path());
        let network = b.network.network_id().expect("in a network");
        let first_join = join_of(&b, a.this);
        let changes = many_changes();
        let (mut request_tx, mut request_rx) = tokio::io::duplex(1 << 20);
        let (mut answer_tx, _answer_rx) = tokio::io::duplex(1 << 20);

        let dialler = async {
            let head = NetworkNameMessage::NetworkName {
                network: *network.as_bytes(),
            };
            frame::send(&mut request_tx, &head).await.expect("send");
            let mut parts = frames(&changes);
            let first = parts.next().expect("a first frame");
            frame::send(&mut request_tx, &first).await.expect("send");
            tokio::time::sleep(Duration::from_millis(100)).await;

            b.network.record_left(a.this, 5).expect("A leaves");
            b.network
                .merge(&[Entry::joined(EndpointAddr::new(a.this.into()), 6, a.this)])
                .expect("A joins again");
            assert_ne!(b.network.membership(a.this), Some(first_join), "a new join");
            assert!(b.network.membership(a.this).is_some(), "a member again");

            for part in parts {
                frame::send(&mut request_tx, &part).await.expect("send");
            }
            frame::send(&mut request_tx, &NetworkNameMessage::End)
                .await
                .expect("send");
            request_tx.shutdown().await.expect("finish");
        };
        let ((), ended) =
            tokio::join!(dialler, answer(&b, &mut answer_tx, &mut request_rx, a.this));

        assert_eq!(ended.expect("read"), Ended::NotMember);
        assert_eq!(holding(&b), Vec::new(), "nothing kept");
    }

    /// Every file in `dir`, by name, with what it holds.
    fn files_in(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(dir)
            .expect("list the folder")
            .map(|entry| {
                let entry = entry.expect("an entry");
                let name = entry.file_name().to_string_lossy().into_owned();
                (name, std::fs::read(entry.path()).expect("read a file"))
            })
            .collect()
    }

    /// `store`'s node as it starts again with nothing but what it saved: its network record read
    /// back from `record` too, and no member running to give it anything.
    fn reopened(store: &NetworkNameStore, record: &Path) -> NetworkNameStore {
        let network =
            Arc::new(NetworkStore::open(record.to_owned(), store.this).expect("read the record"));
        NetworkNameStore::open(
            store.path.clone(),
            store.history_path.clone(),
            store.this,
            network,
        )
    }

    /// A node that stops once its leave staged the name, before the record is saved without the
    /// network, starts again in its network, and with its name, though no member is there to give
    /// it: the leave never happened.
    #[test]
    fn a_node_stopped_before_its_leave_was_saved_keeps_its_name() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let record = dir.path().join("network.json");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        let network = store.network.network_id().expect("in a network");
        store.set(named("alpha")).expect("name it");

        // What the leave does before it saves the record. The node stops there.
        let counter = store.network.counter();
        store.stage(network, counter).expect("staged");

        let store = reopened(&store, &record);
        assert_eq!(store.network.network_id(), Some(network), "in its network");
        assert_eq!(store.current().expect("in a network"), named("alpha"));
        let store = reopened(&store, &record);
        assert_eq!(
            store.current().expect("in a network"),
            named("alpha"),
            "and across another restart"
        );
    }

    /// A node that stops once its leave is saved, before it told anyone, starts again out of its
    /// network.
    #[test]
    fn a_node_stopped_after_its_leave_was_saved_starts_out_of_its_network() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let record = dir.path().join("network.json");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        store.set(named("alpha")).expect("name it");

        store.commit_leave().expect("the leave is saved");

        let store = reopened(&store, &record);
        assert!(
            matches!(store.current(), Err(Error::NotInNetwork)),
            "out of its network"
        );
    }

    /// A node whose leave was saved, but whose staged name stayed, as when it stopped before it
    /// removed it, joins the same network again: it takes no name from what it staged, across a
    /// restart too.
    #[test]
    fn a_name_staged_for_a_saved_leave_is_not_taken_after_joining_again() {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let record = dir.path().join("network.json");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        let network = store.network.network_id().expect("in a network");
        store.set(named("alpha")).expect("name it");
        store.commit_leave().expect("the leave is saved");

        // It stops, and joins the same network again before anything removed the staged name.
        let again = Arc::new(NetworkStore::open(record.clone(), low).expect("read the record"));
        again
            .record_join(
                network,
                1,
                &[Entry::joined(
                    EndpointAddr::new(node(MEMBER).into()),
                    2,
                    low,
                )],
            )
            .expect("join it again");
        let store =
            NetworkNameStore::open(store.path.clone(), store.history_path.clone(), low, again);
        assert_eq!(store.current().expect("in a network"), None, "no name");
        let store = reopened(&store, &record);
        assert_eq!(
            store.current().expect("in a network"),
            None,
            "nor after a restart"
        );
    }

    /// A leave whose record can't be saved, whether before the new record replaced the old one or
    /// after, as when syncing the folder fails, fails and changes nothing: the old record is put
    /// back. The node is in its network with its name, and can still change it, across a restart
    /// too.
    #[test]
    fn a_leave_whose_record_cannot_be_saved_changes_nothing_across_a_restart() {
        use crate::network_store::Fault;

        for fault in [Fault::BeforeReplacing, Fault::AfterReplacing] {
            let (low, _) = ordered_nodes();
            let dir = tempfile::TempDir::new().expect("a temp dir");
            let record = dir.path().join("network.json");
            let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
            let network = store.network.network_id().expect("in a network");
            store.set(named("alpha")).expect("name it");

            let before = files_in(dir.path());
            store.network.fail_next_saves(&[fault]);
            let failed = store.commit_leave();
            assert!(
                matches!(&failed, Err(LeaveFailed::Failed(failed)) if failed.leftovers.is_empty()),
                "{fault:?}: nothing left: {failed:?}"
            );
            assert_eq!(
                files_in(dir.path()),
                before,
                "{fault:?}: every file as it was, and no other"
            );
            assert_eq!(store.network.network_id(), Some(network), "{fault:?}");
            assert_eq!(store.current().expect("in a network"), named("alpha"));
            store.set(named("beta")).expect("change it");

            let store = reopened(&store, &record);
            assert_eq!(
                store.network.network_id(),
                Some(network),
                "{fault:?}: in its network after a restart"
            );
            assert_eq!(
                store.current().expect("in a network"),
                named("beta"),
                "{fault:?}: with its name after a restart"
            );
        }
    }

    /// A leave whose record can't be saved, and whose part-written record can't be removed, says
    /// so, naming the file left: everything else is as it was.
    #[test]
    fn a_leave_that_leaves_a_file_behind_says_so() {
        use crate::network_store::Fault;

        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        let network = store.network.network_id().expect("in a network");
        store.set(named("alpha")).expect("name it");
        let before = files_in(dir.path());

        store.network.fail_next_saves(&[Fault::TempStays]);
        let failed = store.commit_leave();
        let left = dir.path().join("network.json.tmp");
        assert!(
            matches!(
                &failed,
                Err(LeaveFailed::Failed(failed))
                    if failed.leftovers.len() == 1
                        && failed.leftovers[0].contains(&left.display().to_string())
            ),
            "names the file left: {failed:?}"
        );
        let mut after = files_in(dir.path());
        assert!(after.remove("network.json.tmp").is_some(), "the file left");
        assert_eq!(after, before, "every other file as it was");
        assert_eq!(store.network.network_id(), Some(network));
        assert_eq!(store.current().expect("in a network"), named("alpha"));
    }

    /// A leave whose record replaced the old one before saving it failed, and whose old record
    /// can't be put back, has left all the same: it goes on, reports both errors, and the node
    /// starts again out of its network.
    #[test]
    fn a_leave_whose_old_record_cannot_be_put_back_goes_on() {
        use crate::network_store::Fault;

        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let record = dir.path().join("network.json");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        store.set(named("alpha")).expect("name it");

        store
            .network
            .fail_next_saves(&[Fault::AfterReplacing, Fault::BeforeReplacing]);
        let committed = store.commit_leave().expect("the leave goes on");
        assert!(committed.unrestored.is_some(), "both errors reported");
        store.network.finish_leave();
        store.finish_leave();

        let store = reopened(&store, &record);
        assert!(
            matches!(store.current(), Err(Error::NotInNetwork)),
            "out of its network after a restart"
        );
    }

    /// A leave whose record can't be saved, and whose staged name can't be put back, says so:
    /// the node is still in its network, shows its name, and keeps it across a restart.
    #[test]
    fn a_leave_whose_name_cannot_be_put_back_says_so() {
        use crate::network_store::Fault;

        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let record = dir.path().join("network.json");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        let network = store.network.network_id().expect("in a network");
        store.set(named("alpha")).expect("name it");

        store.network.fail_next_saves(&[Fault::BeforeReplacing]);
        store
            .fail_unstage
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let failed = store.commit_leave();
        assert!(
            matches!(
                &failed,
                Err(LeaveFailed::Failed(failed))
                    if failed.leftovers.len() == 1
                        && failed.leftovers[0].contains("could not move the network's name back")
            ),
            "says the name wasn't moved back: {failed:?}"
        );
        assert_eq!(store.network.network_id(), Some(network));
        assert_eq!(store.current().expect("in a network"), named("alpha"));

        let store = reopened(&store, &record);
        assert_eq!(store.network.network_id(), Some(network));
        assert_eq!(
            store.current().expect("in a network"),
            named("alpha"),
            "kept across a restart"
        );
    }

    /// The changes a network ends with when 700 members named it one after another, then each
    /// named it apart from the others: 700 changes, each having seen all 700 members.
    fn crowded_changes() -> Vec<NameChange> {
        const MEMBERS: usize = 700;
        const NOW: u64 = 1_800_000_000_000;

        let makers: Vec<NodeId> = (0..MEMBERS)
            .map(|index| {
                let mut seed = [0u8; 32];
                seed[..8].copy_from_slice(&(index as u64).to_le_bytes());
                seed[31] = 1;
                NodeId::from(SecretKey::from_bytes(&seed).public())
            })
            .collect();
        let mut last = Vec::new();
        for (at, maker) in (NOW..).zip(&makers) {
            last = vec![made(at, &last, *maker, named("one-after-another"))];
        }
        (NOW + 10_000..)
            .zip(&makers)
            .map(|(at, maker)| made(at, &last, *maker, named("apart")))
            .collect()
    }

    /// A member that takes, in batches each within what one exchange used to carry, changes that
    /// together take more than that, 16 MiB, still gives them all to a node that joins, whether it
    /// dials the joining node or the joining node dials it.
    #[tokio::test]
    async fn a_merged_state_past_one_exchanges_old_limit_reaches_a_joining_node() {
        const OLD_LIMIT: usize = 16 * 1024 * 1024;
        let changes = crowded_changes();
        let encoded = |changes: &[NameChange]| {
            postcard::to_allocvec(&to_wire(changes))
                .expect("encode")
                .len()
        };
        assert!(encoded(&changes) > OLD_LIMIT, "more than the old limit");
        let batches: Vec<&[NameChange]> = changes.chunks(changes.len() / 2).collect();
        assert!(batches.iter().all(|batch| encoded(batch) < OLD_LIMIT));

        for joining_dials in [true, false] {
            let dir = tempfile::TempDir::new().expect("a temp dir");
            let (member, joining) = two_members(dir.path());
            let network = member.network.network_id().expect("in a network");
            for batch in &batches {
                member
                    .merge(network, None, batch)
                    .expect("the member takes a batch");
            }
            assert_eq!(holding(&member).len(), changes.len(), "all kept");

            if joining_dials {
                exchange_between(&joining, &member).await;
            } else {
                exchange_between(&member, &joining).await;
            }

            assert_eq!(
                holding(&joining),
                holding(&member),
                "the joining node dials: {joining_dials}"
            );
        }
    }

    /// A store in a network, named "alpha", with its folder and the record's path.
    fn named_alpha() -> (tempfile::TempDir, PathBuf, NetworkNameStore) {
        let (low, _) = ordered_nodes();
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let record = dir.path().join("network.json");
        let store = store_in_network(dir.path(), dir.path().join("network-name.json"), low);
        store.set(named("alpha")).expect("name it");
        (dir, record, store)
    }

    /// A set or a clear whose history, or whose name, can't be saved, failing partway as on a full
    /// disk, fails saying the name is unchanged: every file is as it was, the history put back,
    /// and the node shows the name it had, across a restart too.
    #[test]
    fn a_set_or_clear_that_cannot_be_saved_changes_nothing() {
        use crate::network_store::Fault;

        for name in [named("beta"), None] {
            for faults in [
                vec![Some(Fault::BeforeReplacing)],
                vec![None, Some(Fault::BeforeReplacing)],
            ] {
                let (dir, record, store) = named_alpha();
                let before = files_in(dir.path());

                store.fail_next_saves(&faults);
                let failed = store.set(name.clone());
                assert!(
                    matches!(&failed, Err(SetFailed::Unsaved(failed)) if failed.leftovers.is_empty()),
                    "{name:?} {faults:?}: {failed:?}"
                );
                assert_eq!(files_in(dir.path()), before, "{name:?} {faults:?}: files");
                assert_eq!(store.current().expect("in a network"), named("alpha"));
                let store = reopened(&store, &record);
                assert_eq!(
                    store.current().expect("in a network"),
                    named("alpha"),
                    "{name:?} {faults:?}: after a restart"
                );
            }
        }
    }

    /// A set or a clear whose name can't be saved, and whose history can't be put back, says so,
    /// naming the history file: the name is unchanged, across a restart too.
    #[test]
    fn a_set_or_clear_whose_history_cannot_be_put_back_says_so() {
        use crate::network_store::Fault;

        for name in [named("beta"), None] {
            let (dir, record, store) = named_alpha();
            let before = files_in(dir.path());

            store.fail_next_saves(&[
                None,
                Some(Fault::BeforeReplacing),
                Some(Fault::BeforeReplacing),
            ]);
            let failed = store.set(name.clone());
            let history = store.history_path.display().to_string();
            assert!(
                matches!(
                    &failed,
                    Err(SetFailed::Unsaved(failed))
                        if failed.leftovers.len() == 1 && failed.leftovers[0].contains(&history)
                ),
                "{name:?}: {failed:?}"
            );
            assert_eq!(
                files_in(dir.path()).get("network-name.json"),
                before.get("network-name.json"),
                "{name:?}: the name's file as it was"
            );
            assert_eq!(store.current().expect("in a network"), named("alpha"));
            let store = reopened(&store, &record);
            assert_eq!(
                store.current().expect("in a network"),
                named("alpha"),
                "{name:?}: after a restart"
            );
        }
    }

    /// A set or a clear whose name replaced the old one before saving it failed, as when syncing
    /// the folder fails, says the name is changed all the same: the node shows the new one, as a
    /// restart reads it.
    #[test]
    fn a_set_or_clear_saved_but_not_synced_shows_what_was_saved() {
        use crate::network_store::Fault;

        for name in [named("beta"), None] {
            let (_dir, record, store) = named_alpha();
            let generation = store.generation();

            store.fail_next_saves(&[None, Some(Fault::AfterReplacing)]);
            let failed = store.set(name.clone());
            assert!(
                matches!(&failed, Err(SetFailed::Unfinished(_))),
                "{name:?}: {failed:?}"
            );
            assert_eq!(store.current().expect("in a network"), name, "shown");
            assert!(store.generation() > generation, "shared with members");
            let store = reopened(&store, &record);
            assert_eq!(
                store.current().expect("in a network"),
                name,
                "{name:?}: after a restart"
            );
        }
    }

    /// A set whose history can't be saved, and whose part-written history can't be removed, says
    /// so, naming the file left: everything else is as it was.
    #[test]
    fn a_set_that_leaves_a_file_behind_says_so() {
        use crate::network_store::Fault;

        let (dir, record, store) = named_alpha();
        let before = files_in(dir.path());

        store.fail_next_saves(&[Some(Fault::TempStays)]);
        let failed = store.set(named("beta"));
        let left = "network-name-history.json.tmp";
        assert!(
            matches!(
                &failed,
                Err(SetFailed::Unsaved(failed))
                    if failed.leftovers.len() == 1 && failed.leftovers[0].contains(left)
            ),
            "names the file left: {failed:?}"
        );
        let mut after = files_in(dir.path());
        assert!(after.remove(left).is_some(), "the file left");
        assert_eq!(after, before, "every other file as it was");
        let store = reopened(&store, &record);
        assert_eq!(store.current().expect("in a network"), named("alpha"));
    }
}
