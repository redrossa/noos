//! The node's network record: what it is in, who is in it with it, and how each of
//! them was last reached.
//!
//! [`NetworkStore`] is the only thing that reads or writes
//! [`Config::network_path`](crate::Config::network_path). It keeps the record in memory
//! behind a lock, which is what the local socket answers come from, and writes the file
//! after every change, so the file is never behind the memory and a restart picks up
//! where the last run left off.
//!
//! # The file
//!
//! JSON, so a person can read their own node's state:
//!
//! ```json
//! {
//!   "version": 1,
//!   "network": "6b1ce0a2f3d40785c9e1b6a5d4c3b2a1",
//!   "members": [
//!     { "id": "ae58ff88…02b6", "addrs": [{ "Ip": "10.0.0.2:44300" }] }
//!   ]
//! }
//! ```
//!
//! - **`version`** is the shape of the file, not of the network. It exists so a later
//!   shape — the per-member generation and removal markers member-list merging needs
//!   — is told apart from this one instead of misread as an empty member list. A record
//!   of a version this build does not understand is reported, never half-read.
//! - **`network`** is this node's [`NetworkId`], or `null` for no network.
//! - **`members`** holds one entry per other member: its node ID and the
//!   [`EndpointAddr`] it was last known on. The addresses are stored because there is
//!   often no way to look one up. In
//!   [`NetworkMode::LocalOnly`](crate::NetworkMode::LocalOnly) a member is only
//!   dialable on an address a member was told about.
//!
//! The file's absence means **no network**, which is different from a network with no
//! members, so a node in no network writes no file at all. Mode `0600`, like the secret
//! key: the record names who this node trusts.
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
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};

use crate::{Error, Member, Network, NetworkId, NodeId, Result, fs};

/// The record shape this build reads and writes.
///
/// Bump it when [`StoredRecord`] changes shape, so an older or newer file is refused by
/// name rather than misread.
const RECORD_VERSION: u32 = 1;

/// The node's network record, in memory and on disk.
#[derive(Debug)]
pub(crate) struct NetworkStore {
    /// `<data_dir>/network.json`: where the record is saved.
    path: PathBuf,
    /// The record every request reports and every change updates.
    ///
    /// The lock is held for the whole of a change, including its write, which is a short
    /// local file write. It is never held across an `await`.
    state: Mutex<NetworkState>,
}

/// The in-memory record: which network, and who is in it with this node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NetworkState {
    /// The network this node is in, or `None` for none.
    network: Option<NetworkId>,
    /// Every other member, sorted by node ID.
    members: Vec<MemberRecord>,
}

impl NetworkState {
    /// The record of a node that is in no network.
    fn empty() -> Self {
        Self {
            network: None,
            members: Vec::new(),
        }
    }
}

/// One member of this node's network, and how to dial it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MemberRecord {
    /// The member's node ID, which is the key it is dialled by.
    node: NodeId,
    /// Where this node last knew that member to be: its ID plus direct addresses
    /// and relay. Empty addresses still identify the member, which is enough to keep it
    /// a member, though not enough to reach it.
    addr: EndpointAddr,
}

/// The file: [`RECORD_VERSION`] and the record.
#[derive(Serialize, Deserialize)]
struct StoredRecord {
    /// The shape of this file: [`RECORD_VERSION`].
    version: u32,
    /// The network ID as hex, or `null` for no network.
    network: Option<String>,
    /// One [`EndpointAddr`] per other member: each carries the member's node ID.
    members: Vec<EndpointAddr>,
}

impl NetworkStore {
    /// Read the record at `path`, or start an empty one where the file is not there.
    ///
    /// A record this build cannot read is an error, not an empty network: a node that
    /// silently started over would quietly stop trusting the members it had.
    pub(crate) fn open(path: PathBuf) -> Result<NetworkStore> {
        // A `.tmp` left by a run killed between writing and renaming is not a record, and
        // nothing here reads it, so it goes before anything looks at the directory again.
        fs::remove_if_present(&temp_path(&path))?;

        let state = read_record(&path)?.unwrap_or_else(NetworkState::empty);

        Ok(NetworkStore {
            path,
            state: Mutex::new(state),
        })
    }

    /// What this node's network is, as `noos net` reports it.
    ///
    /// Every member is reported with `connection: None`: whether a link is open right now
    /// is something only a dial can tell, and links come with `ping`.
    pub(crate) fn network(&self) -> Network {
        let state = self.lock();

        Network {
            network: state.network,
            members: state
                .members
                .iter()
                .map(|record| Member {
                    node: record.node,
                    connection: None,
                })
                .collect(),
        }
    }

    /// Whether `node` is a member of this node's network.
    ///
    /// Membership from the record, which is stored rather than observed: `true` says this
    /// node trusts that node enough to answer it, not that anything is dialable now.
    pub(crate) fn is_member(&self, node: NodeId) -> bool {
        let state = self.lock();

        state.members.iter().any(|record| record.node == node)
    }

    /// Where this node would dial `node`, if it is a member: its membership and its dialable
    /// address, in one lookup.
    ///
    /// `None` means this node does not list `node` at all, which is what lets it refuse to act
    /// on a node ID it does not trust before dialling anyone. A member whose record holds no
    /// addresses is still `Some`: it is a member, and it simply cannot be reached from what this
    /// node has, which is a thing the dial is what reports.
    pub(crate) fn member_addr(&self, node: NodeId) -> Option<EndpointAddr> {
        let state = self.lock();

        state
            .members
            .iter()
            .find(|record| record.node == node)
            .map(|record| record.addr.clone())
    }

    /// The network this node is in, or `None` for none.
    ///
    /// A join is refused before anyone is dialled on the strength of this, because a node
    /// is in one network at a time.
    pub(crate) fn network_id(&self) -> Option<NetworkId> {
        let state = self.lock();

        state.network
    }

    /// Record `member` as a member of this node's network, and save the record.
    ///
    /// This is what an announcement does. A member already in the record has its address
    /// replaced rather than listed twice: an announcement also says where that member is
    /// now, and one address per member is what keeps a member list the same everywhere.
    pub(crate) fn add_member(&self, member: EndpointAddr) -> Result<()> {
        self.update(|state| {
            upsert(&mut state.members, member);
            Ok(())
        })
    }

    /// Admit `joiner` to this node's network, starting one if it has none, and answer
    /// with what the joiner needs: the network, and every member of it except the joiner.
    ///
    /// A node already holding a record for `joiner` keeps one, with the address it was
    /// just offered. That is what makes a join whose answer was lost recoverable: the
    /// joiner is a member here whether the answer arrived or not, and joining again with
    /// a new code reports the same network instead of adding the node a second time.
    ///
    /// The record is saved before the answer is composed, so nothing the joiner is told
    /// about outlives the file that says it.
    ///
    /// The members it reports are also the members to tell: who an announcement has to reach
    /// and who the answer names are the same set, and neither is the joiner.
    pub(crate) fn accept_join(
        &self,
        joiner: EndpointAddr,
    ) -> Result<(NetworkId, Vec<EndpointAddr>)> {
        let node = NodeId::from(joiner.id);

        self.update(|state| {
            let network = state.network.unwrap_or_else(NetworkId::generate);
            state.network = Some(network);
            upsert(&mut state.members, joiner);

            let others = state
                .members
                .iter()
                .filter(|record| record.node != node)
                .map(|record| record.addr.clone())
                .collect();

            Ok((network, others))
        })
    }

    /// Record the join this node made: the network it joined, and every member its
    /// inviter listed, each on the address its inviter knew it on.
    ///
    /// Refused if this node is already in a *different* network. Two member lists merging
    /// into one network nobody agreed to is worse than refusing the join, and it is the
    /// same rule the local socket enforces before a join is even dialled.
    pub(crate) fn record_join(&self, network: NetworkId, members: &[EndpointAddr]) -> Result<()> {
        self.update(|state| {
            match state.network {
                // Two member lists merging into one network nobody agreed to is worse than
                // refusing the join.
                Some(existing) if existing != network => {
                    return Err(Error::AlreadyInNetwork { network: existing });
                }
                _ => state.network = Some(network),
            }

            state.network = Some(network);
            for member in members {
                upsert(&mut state.members, member.clone());
            }

            Ok(())
        })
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

        candidate.members.sort_by_key(|record| record.node);
        write_record(&self.path, &candidate)?;
        *state = candidate;

        Ok(done)
    }

    fn lock(&self) -> MutexGuard<'_, NetworkState> {
        self.state.lock().expect("network record lock")
    }
}

/// Save `state` to `path`: a new private file, synced, renamed over the record, and the
/// directory synced so the rename itself holds.
///
/// A leftover `temp_path` is cleared first: `create_private_file` refuses a name that is
/// already taken, and a previous run killed part-way is exactly how it can be.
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
    // The contents are durable before the rename puts them where a reader looks.
    file.sync_all()?;
    drop(file);

    std::fs::rename(&temp, path)?;
    if let Some(dir) = path.parent() {
        fs::sync_dir(dir)?;
    }

    Ok(())
}

/// Read the record at `path`. `Ok(None)` means the file is not there, which is the whole
/// meaning of "this node is in no network".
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
    // this build reads" is the true report, not "missing field `members`".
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

/// The file's contents as a record: the network ID parsed from hex, and one member per
/// address, in the order the record is kept in.
fn from_stored(stored: StoredRecord) -> Result<NetworkState> {
    let network = match stored.network {
        Some(text) => Some(text.parse::<NetworkId>()?),
        None => None,
    };

    let mut members: Vec<MemberRecord> = stored
        .members
        .into_iter()
        .map(|addr| MemberRecord {
            node: NodeId::from(addr.id),
            addr,
        })
        .collect();
    members.sort_by_key(|record| record.node);

    Ok(NetworkState { network, members })
}

/// The record as the file holds it.
fn to_stored(state: &NetworkState) -> StoredRecord {
    StoredRecord {
        version: RECORD_VERSION,
        network: state.network.map(|id| id.to_string()),
        members: state
            .members
            .iter()
            .map(|record| record.addr.clone())
            .collect(),
    }
}

/// List `member`, or move it to the address it just came in on.
fn upsert(members: &mut Vec<MemberRecord>, member: EndpointAddr) {
    let node = NodeId::from(member.id);

    match members.iter_mut().find(|record| record.node == node) {
        Some(record) => record.addr = member,
        None => members.push(MemberRecord { node, addr: member }),
    }
}

/// A record on disk that this build cannot use.
fn unreadable_record(message: String) -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        message,
    ))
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
        os::unix::fs::PermissionsExt,
    };

    use iroh::{EndpointAddr, SecretKey, TransportAddr};
    use tempfile::TempDir;

    use super::*;

    /// A node ID that is a real ed25519 key, so it behaves like a member's.
    fn node(seed: u8) -> NodeId {
        NodeId::from(SecretKey::from_bytes(&[seed; 32]).public())
    }

    /// A member record: `node`, dialable on `addr`.
    fn member(node: NodeId, port: u16) -> MemberRecord {
        MemberRecord {
            node,
            addr: addr(node, port),
        }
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
                state.members.push(member(node(1), 44300));
                state.members.push(member(node(2), 44301));
                Ok(())
            })
            .expect("save a network record");
    }

    #[test]
    fn a_saved_network_loads_back() {
        let dir = Dir::new();
        let first = NetworkStore::open(dir.path()).expect("open an empty record");
        fill(&first);

        let again = NetworkStore::open(dir.path()).expect("open it again");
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
    fn a_saved_record_keeps_each_member_with_the_address_it_was_reached_on() {
        let dir = Dir::new();
        let first = NetworkStore::open(dir.path()).expect("open an empty record");
        fill(&first);

        let again = NetworkStore::open(dir.path()).expect("open it again");
        let state = again.lock();

        // Sorted, because that is the order the record is kept in.
        let mut expected = vec![member(node(1), 44300), member(node(2), 44301)];
        expected.sort_by_key(|record| record.node);

        assert_eq!(
            state.members, expected,
            "a member without the address it was last reached on could not be dialled \
             after a restart, which is the point of storing it",
        );
    }

    #[test]
    fn a_missing_record_means_no_network() {
        let dir = Dir::new();
        let store = NetworkStore::open(dir.path()).expect("nothing is there yet");

        let network = store.network();
        assert_eq!(
            network,
            Network::default(),
            "no file means no network, not an empty network",
        );
        assert!(
            !dir.path().exists(),
            "a node in no network writes no record: {}",
            dir.path().display(),
        );
    }

    #[test]
    fn the_record_is_private_to_its_owner() {
        let dir = Dir::new();
        let store = NetworkStore::open(dir.path()).expect("open an empty record");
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
        let store = NetworkStore::open(dir.path()).expect("open an empty record");
        fill(&store);

        let text = dir.text();
        let value: serde_json::Value = serde_json::from_str(&text).expect("a JSON record");

        assert_eq!(
            value["version"].as_u64(),
            Some(RECORD_VERSION as u64),
            "the file has to say which shape it is, so a later one is not misread: {text}",
        );
        assert_eq!(
            value["network"].as_str(),
            Some(network_id(7).to_string().as_str()),
            "the network ID is the readable hex `noos net` prints: {text}",
        );

        let members = value["members"].as_array().expect("a member list");
        assert_eq!(members.len(), 2, "{text}");

        let member = members
            .iter()
            .find(|member| member["id"].as_str() == Some(node(1).to_string().as_str()))
            .unwrap_or_else(|| panic!("each member is named by its node ID: {text}"));
        assert!(
            member["addrs"]
                .to_string()
                .contains(&SocketAddr::from((Ipv4Addr::LOCALHOST, 44300)).to_string(),),
            "and by where it was last reachable: {text}",
        );
    }

    #[test]
    fn a_record_of_another_version_is_refused() {
        let dir = Dir::new();
        std::fs::write(dir.path(), r#"{"version":2,"network":null,"members":[]}"#)
            .expect("write a record of a newer shape");

        let err = NetworkStore::open(dir.path()).expect_err("this build cannot read version 2");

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

    /// Version first, so a shape this build does not know is named as one even when it is
    /// missing fields this build would need.
    #[test]
    fn a_record_with_no_version_is_refused() {
        let dir = Dir::new();
        std::fs::write(dir.path(), r#"{"network":null,"members":[]}"#)
            .expect("write a record that does not say what shape it is");

        let err = NetworkStore::open(dir.path()).expect_err("no version means no shape");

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

        let err = NetworkStore::open(dir.path()).expect_err("a corrupt record is not empty");

        assert!(matches!(err, Error::Io(_)), "{err:?}");
    }

    /// A run killed between writing the temp file and renaming it leaves the temp file
    /// behind. The record it was replacing is still the record.
    #[test]
    fn an_interrupted_write_leaves_the_old_record_in_place() {
        let dir = Dir::new();
        let first = NetworkStore::open(dir.path()).expect("open an empty record");
        fill(&first);

        std::fs::write(
            temp_path(&dir.path()),
            "{\"version\":1,\"network\":\"half-writt",
        )
        .expect("leave a half-written write behind");

        let again = NetworkStore::open(dir.path()).expect("open the record again");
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
    #[test]
    fn a_change_that_cannot_be_saved_is_not_applied() {
        let dir = Dir::new();
        let first = NetworkStore::open(dir.path()).expect("open an empty record");
        fill(&first);
        let before = first.network();

        // A directory this node may not write to, which is how the write really fails.
        std::fs::set_permissions(dir.0.path(), std::fs::Permissions::from_mode(0o500))
            .expect("make the directory unwritable");

        let result = first.update(|state| {
            state.members.push(member(node(3), 44302));
            Ok(())
        });

        // Writable again before anything else, including the temp dir being removed.
        std::fs::set_permissions(dir.0.path(), std::fs::Permissions::from_mode(0o700))
            .expect("make it writable again");

        let err = result.expect_err("the write cannot succeed");
        assert!(matches!(err, Error::Io(_)), "{err:?}");
        assert_eq!(first.network(), before, "the change was not applied");
        assert_eq!(
            NetworkStore::open(dir.path())
                .expect("open the record again")
                .network(),
            before,
            "and the file still holds the old record",
        );
    }

    #[test]
    fn members_are_reported_without_a_link() {
        let dir = Dir::new();
        let store = NetworkStore::open(dir.path()).expect("open an empty record");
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
        let store = NetworkStore::open(dir.path()).expect("open an empty record");

        // Pushed in the opposite order to the one they sort to.
        store
            .update(|state| {
                state.members.push(member(node(9), 44300));
                state.members.push(member(node(1), 44301));
                Ok(())
            })
            .expect("save a record");

        let network = store.network();
        let ids: Vec<_> = network.members.iter().map(|m| m.node).collect();
        let mut sorted = ids.clone();
        sorted.sort();

        assert_eq!(ids, sorted, "{network:?}");
        assert_eq!(
            NetworkStore::open(dir.path())
                .expect("open the record again")
                .network()
                .members,
            network.members,
            "the file holds them in the same order",
        );
    }

    /// Whether a node may be answered at all is what the record says, not whether
    /// anything is dialable right now.
    #[test]
    fn a_record_says_who_is_a_member() {
        let dir = Dir::new();
        let store = NetworkStore::open(dir.path()).expect("open an empty record");
        fill(&store);

        assert!(store.is_member(node(1)), "the record names this one");
        assert!(store.is_member(node(2)), "and this one");
        assert!(
            !store.is_member(node(3)),
            "a node the record does not name is not a member, however reachable it is",
        );
    }

    /// What an announcement does to the record.
    #[test]
    fn an_announcement_adds_a_member_and_is_kept() {
        let dir = Dir::new();
        let store = NetworkStore::open(dir.path()).expect("open an empty record");
        fill(&store);

        store
            .add_member(addr(node(3), 44302))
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

        let again = NetworkStore::open(dir.path()).expect("open the record again");
        assert_eq!(
            again.network(),
            network,
            "an announcement a node did not write down would be gone after a restart",
        );
    }

    /// What a join does to the node that admits it.
    #[test]
    fn accepting_a_join_starts_a_network_when_there_is_none() {
        let dir = Dir::new();
        let store = NetworkStore::open(dir.path()).expect("open an empty record");

        let (network, others) = store
            .accept_join(addr(node(1), 44300))
            .expect("admit the first joiner");

        assert_eq!(
            store.network_id(),
            Some(network),
            "the node is in a network now"
        );
        assert!(
            others.is_empty(),
            "and it had no other member to tell: {others:?}"
        );
        assert!(store.is_member(node(1)), "the joiner is a member");

        let again = NetworkStore::open(dir.path()).expect("open the record again");
        assert_eq!(
            again.network(),
            store.network(),
            "a network a node did not write down would be gone after a restart",
        );
    }

    /// A joiner is told the members it has never met, and not itself.
    #[test]
    fn accepting_a_join_answers_with_the_other_members_only() {
        let dir = Dir::new();
        let store = NetworkStore::open(dir.path()).expect("open an empty record");
        fill(&store);

        let (network, others) = store
            .accept_join(addr(node(3), 44302))
            .expect("admit a joiner to a network that already has members");

        assert_eq!(
            network,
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
        let store = NetworkStore::open(dir.path()).expect("open an empty record");

        let (first, _) = store
            .accept_join(addr(node(1), 44300))
            .expect("admit a joiner whose answer is lost");
        let (again, others) = store
            .accept_join(addr(node(1), 45000))
            .expect("admit the same node again with a new code");

        assert_eq!(first, again, "the same network, not a second one");
        assert_eq!(
            store.network().members.len(),
            1,
            "listed once: {:?}",
            store.network()
        );

        // The second join's address won, because it is the one that just worked.
        let record = store.lock();
        assert_eq!(
            record.members[0].addr,
            addr(node(1), 45000),
            "and on the address it joined from",
        );
        assert!(
            others.is_empty(),
            "the node still has no other member: {others:?}"
        );
    }

    /// What a join does to the node that made it.
    #[test]
    fn recording_a_join_keeps_every_member_it_was_told_with_its_address() {
        let dir = Dir::new();
        let store = NetworkStore::open(dir.path()).expect("open an empty record");

        store
            .record_join(network_id(7), &[addr(node(1), 44300), addr(node(2), 44301)])
            .expect("record the join");

        let network = store.network();
        assert_eq!(network.network, Some(network_id(7)));
        assert!(store.is_member(node(1)), "{network:?}");
        assert!(store.is_member(node(2)), "{network:?}");

        let state = store.lock();
        let mut expected = vec![member(node(1), 44300), member(node(2), 44301)];
        expected.sort_by_key(|record| record.node);

        assert_eq!(
            state.members, expected,
            "the addresses are what makes a member dialable after a restart",
        );

        let again = NetworkStore::open(dir.path()).expect("open the record again");
        assert_eq!(again.network(), network);
    }

    /// A node is in one network: the record refuses to merge another one into it.
    #[test]
    fn recording_a_join_into_another_network_is_refused_and_changes_nothing() {
        let dir = Dir::new();
        let store = NetworkStore::open(dir.path()).expect("open an empty record");
        fill(&store);
        let before = store.network();

        let err = store
            .record_join(network_id(9), &[addr(node(4), 44303)])
            .expect_err("this node is already in a network");

        assert!(
            matches!(err, Error::AlreadyInNetwork { network } if network == network_id(7)),
            "the refusal names the network this node is in: {err:?}",
        );
        assert_eq!(store.network(), before, "and the record is as it was");
        assert!(
            !store.is_member(node(4)),
            "including the member the refused join listed: {:?}",
            store.network(),
        );
    }

    /// Announcing a member again says where it is now, rather than listing it twice.
    #[test]
    fn an_announcement_moves_a_member_rather_than_duplicating_it() {
        let dir = Dir::new();
        let store = NetworkStore::open(dir.path()).expect("open an empty record");
        fill(&store);

        store
            .add_member(addr(node(1), 45000))
            .expect("announce a member that is already a member");

        let state = store.lock();
        assert_eq!(state.members.len(), 2, "one record per member: {state:?}");

        let record = state
            .members
            .iter()
            .find(|record| record.node == node(1))
            .expect("the member is still listed");
        assert_eq!(
            record.addr,
            addr(node(1), 45000),
            "and it is listed where it was just announced, not where it used to be",
        );
    }
}
