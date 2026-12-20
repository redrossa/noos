use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use iroh::EndpointId;
use serde::{Deserialize, Serialize};

use crate::{NodeId, Result, fs, network_store::NetworkStore};

const FILE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    nodes: Vec<EndpointId>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Adding {
    Added,
    NotMember,
}

#[derive(Debug)]
pub(crate) struct AcceptRuns {
    path: PathBuf,
    nodes: Mutex<BTreeSet<NodeId>>,
}

impl AcceptRuns {
    pub(crate) fn open(path: PathBuf, network: &NetworkStore) -> Result<std::sync::Arc<Self>> {
        fs::remove_if_present(&fs::temp_path(&path))?;
        let nodes = read_file(&path)?;
        let store = std::sync::Arc::new(AcceptRuns {
            path,
            nodes: Mutex::new(nodes),
        });

        store.retain(&network.member_ids());
        let hearing = std::sync::Arc::clone(&store);
        network.on_members_changed(move |members| hearing.retain(members));

        Ok(store)
    }

    pub(crate) fn allows(&self, node: NodeId) -> bool {
        self.lock().contains(&node)
    }

    pub(crate) fn list(&self) -> Vec<NodeId> {
        let mut nodes: Vec<NodeId> = self.lock().iter().copied().collect();
        nodes.sort_by_key(std::string::ToString::to_string);
        nodes
    }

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

fn read_file(path: &Path) -> Result<BTreeSet<NodeId>> {
    let Some(stored) =
        fs::read_known_json(path, FILE_VERSION, |stored: &StoredFile| stored.version)?
    else {
        return Ok(BTreeSet::new());
    };

    Ok(stored.nodes.into_iter().map(NodeId::from).collect())
}

fn write_file(path: &Path, nodes: &BTreeSet<NodeId>) -> Result<()> {
    if nodes.is_empty() {
        return fs::remove_synced(path);
    }

    let stored = StoredFile {
        version: FILE_VERSION,
        nodes: nodes.iter().map(|node| EndpointId::from(*node)).collect(),
    };
    fs::write_json(path, &stored)
}
