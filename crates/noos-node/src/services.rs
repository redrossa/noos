//! The names the nodes of a network expose, and how members give each other theirs.

use crate::{NodeId, SocketName};

/// One name exposed somewhere in the network, and the nodes that expose it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// The name.
    pub name: SocketName,
    /// The nodes that expose it, this node among them when it does, ordered by node ID.
    pub nodes: Vec<NodeId>,
}
