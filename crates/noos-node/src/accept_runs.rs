//! The members a node lets run commands on it, and where it keeps them.
//!
//! # The problem
//!
//! `noos run` lets a member start any program on a node, as the user that node runs as. That is
//! as much as a login, so a node lets nobody do it until its owner says which members may, by
//! node ID: `noos accept-runs add`. Being a member of the network isn't enough on its own.
//!
//! # Only members, and only while they are
//!
//! Only a member can be added. One that stops being a member, because it left or was removed, or
//! because this node left the network, is dropped there and then: the list hears of every change
//! to the network record (see [`NetworkStore::on_members_changed`]). So a node that left and is
//! invited back may run nothing until it is added again.
//!
//! Adding a member and the member leaving can't cross: adding checks membership and changes the
//! list under the network record's lock, which is the lock a leave is recorded under, and the
//! list's own lock is always taken after it.
//!
//! # What is kept
//!
//! The node IDs, in [`Config::accept_runs_path`](crate::Config::accept_runs_path), so the list
//! survives a restart. Written the way the network record is: a private temp file, synced,
//! renamed over the old one. An empty list is no file.

use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use iroh::EndpointId;
use serde::{Deserialize, Serialize};

use crate::{Error, NodeId, Result, fs, network_store::NetworkStore};

/// The shape of [`Config::accept_runs_path`](crate::Config::accept_runs_path).
const FILE_VERSION: u32 = 1;

/// The file.
#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    /// The node IDs, as hex.
    nodes: Vec<EndpointId>,
}

/// What [`AcceptRuns::add`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Adding {
    /// The member may run commands on this node, as it may have already.
    Added,
    /// The node isn't a member of this node's network, so nothing changed.
    NotMember,
}

/// The members this node lets run commands on it, in memory and in its data folder.
#[derive(Debug)]
pub(crate) struct AcceptRuns {
    /// `<data_dir>/accept-runs.json`.
    path: PathBuf,
    nodes: Mutex<BTreeSet<NodeId>>,
}

impl AcceptRuns {
    /// The list kept at `path`, with the nodes that aren't members of `network` any more dropped,
    /// and from then on dropped as they stop being members.
    ///
    /// No file is nobody. A file this build can't read stops the node from starting, as the
    /// network record does.
    pub(crate) fn open(path: PathBuf, network: &NetworkStore) -> Result<std::sync::Arc<Self>> {
        fs::remove_if_present(&temp_path(&path))?;
        let nodes = read_file(&path)?;
        let store = std::sync::Arc::new(AcceptRuns {
            path,
            nodes: Mutex::new(nodes),
        });

        // A member may have left while this node wasn't running to hear of it.
        store.retain(&network.member_ids());
        let hearing = std::sync::Arc::clone(&store);
        network.on_members_changed(move |members| hearing.retain(members));

        Ok(store)
    }

    /// Whether `node` may run commands on this node.
    pub(crate) fn allows(&self, node: NodeId) -> bool {
        self.lock().contains(&node)
    }

    /// Every node that may, ordered as their IDs are written.
    pub(crate) fn list(&self) -> Vec<NodeId> {
        let mut nodes: Vec<NodeId> = self.lock().iter().copied().collect();
        nodes.sort_by_key(std::string::ToString::to_string);
        nodes
    }

    /// Let `node` run commands on this node, if it is a member of `network`.
    pub(crate) fn add(&self, network: &NetworkStore, node: NodeId) -> Result<Adding> {
        network.with_members(|members| {
            if !members.contains(&node) {
                return Ok(Adding::NotMember);
            }

            let mut nodes = self.lock();
            if !nodes.contains(&node) {
                let mut changed = nodes.clone();
                changed.insert(node);
                write_file(&self.path, &changed)?;
                *nodes = changed;
            }
            Ok(Adding::Added)
        })
    }

    /// Stop letting `node` run commands on this node. `false` when it wasn't allowed to.
    pub(crate) fn remove(&self, node: NodeId) -> Result<bool> {
        let mut nodes = self.lock();
        if !nodes.contains(&node) {
            return Ok(false);
        }

        let mut changed = nodes.clone();
        changed.remove(&node);
        write_file(&self.path, &changed)?;
        *nodes = changed;

        Ok(true)
    }

    /// Drop every node that isn't one of `members`.
    ///
    /// In memory whatever happens: a node is never let in for a write that failed. The file
    /// follows, and one that can't be written now is written by the next change, or dropped
    /// again from as the node next starts.
    fn retain(&self, members: &BTreeSet<NodeId>) {
        let mut nodes = self.lock();
        if nodes.is_subset(members) {
            return;
        }

        nodes.retain(|node| members.contains(node));
        let _ = write_file(&self.path, &nodes);
    }

    fn lock(&self) -> MutexGuard<'_, BTreeSet<NodeId>> {
        self.nodes.lock().expect("accept-runs lock")
    }
}

/// The nodes kept at `path`: none when there is no file.
fn read_file(path: &Path) -> Result<BTreeSet<NodeId>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(err) => return Err(Error::Io(err)),
    };
    let unreadable = |why: String| {
        Error::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} could not be read: {why}", path.display()),
        ))
    };

    let stored: StoredFile =
        serde_json::from_str(&text).map_err(|err| unreadable(err.to_string()))?;
    if stored.version != FILE_VERSION {
        return Err(unreadable(format!(
            "version {} is not one this build knows",
            stored.version
        )));
    }

    Ok(stored.nodes.into_iter().map(NodeId::from).collect())
}

/// Save `nodes` to `path`: a private temp file, synced, renamed over the old one. None is no file
/// at all.
fn write_file(path: &Path, nodes: &BTreeSet<NodeId>) -> Result<()> {
    if nodes.is_empty() {
        fs::remove_if_present(path)?;
    } else {
        let stored = StoredFile {
            version: FILE_VERSION,
            nodes: nodes.iter().map(|node| EndpointId::from(*node)).collect(),
        };
        let bytes = serde_json::to_vec_pretty(&stored).map_err(|err| {
            Error::Io(io::Error::new(
                io::ErrorKind::InvalidData,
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
    }

    if let Some(dir) = path.parent() {
        fs::sync_dir(dir)?;
    }
    Ok(())
}

/// The file a half-finished write leaves behind.
fn temp_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}
