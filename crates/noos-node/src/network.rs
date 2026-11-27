//! What a node reports about itself: which network it is in, who is in it with it, and
//! which of them it has a link open to right now.

use std::time::Duration;

use crate::{NetworkId, NodeId};

/// A node's view of its own network, as printed by `noos net`.
///
/// Three things here are easy to confuse:
/// - **`network`** is which network this node is in at all. `None` means it is in
///   none: a node belongs to at most one network, so it must `leave` before it can
///   `join` another.
/// - **`members`** are the other nodes this node trusts, stored on disk. Membership
///   belongs to the network rather than to a pair of nodes, so every member lists
///   every other member whether or not it ever met them.
/// - **`connection`** on each member is a link open right now. Membership does not
///   imply one: a member that is offline is still a member, and a member that is
///   reachable is usually not connected, because links are dialled when a request
///   needs them.
///
/// This node is never in its own [`members`](Self::members) list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Network {
    /// Which network this node is in, or `None` if it is in none yet.
    pub network: Option<NetworkId>,
    /// Every other member of this node's network, sorted by node ID.
    ///
    /// Members that left are not listed.
    pub members: Vec<Member>,
}

impl Network {
    /// Whether `node` is a member of this node's network.
    ///
    /// This node's own ID is not a member of its own network, and neither is a
    /// member that has left.
    pub fn is_member(&self, node: NodeId) -> bool {
        self.members.iter().any(|member| member.node == node)
    }

    /// This node's record for `node`, if it is a member.
    pub fn member(&self, node: NodeId) -> Option<&Member> {
        self.members.iter().find(|member| member.node == node)
    }
}

/// A member of this node's network, and how it is reachable right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The member's node ID.
    pub node: NodeId,
    /// How a link to this member travels, or `None` when no link is open now.
    ///
    /// `None` means *trusted, not connected*, which is the normal state: this node
    /// dials a member when it needs it and closes the link afterwards.
    ///
    /// Nothing reports a route yet. Only a dial can tell how a link travels, and until
    /// `ping` exists `noos net` answers from the stored record, which holds no links.
    pub connection: Option<Route>,
}

/// How a link to another node travels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// A direct QUIC path: packets go between the two nodes with no relay in
    /// between.
    Direct,
    /// Traffic is forwarded by a relay server, used when a direct path could not
    /// be established or found.
    Relayed,
}

/// The reply to a ping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pong {
    /// Round-trip time: from sending the ping to receiving this pong.
    ///
    /// Includes the other node's handling time, so it measures the whole exchange,
    /// not just the path.
    pub rtt: Duration,
}
