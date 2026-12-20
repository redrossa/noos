//! What a node reports about itself: which network it is in, who is in it with it, and
//! which of them it has a link to.

use std::time::Duration;

use serde::{Deserialize, Serialize};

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
/// - **`connection`** on each member is whether this node holds a connection to it right now, and
///   which link that connection travels on. Membership does not imply one: a member that is offline
///   is still a member, and a member that is reachable is usually reported with no link, because a
///   connection exists only after something has dialled it — a ping, or an announcement — and is
///   hung up once it has gone unused.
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
    #[must_use]
    pub fn is_member(&self, node: NodeId) -> bool {
        self.members.iter().any(|member| member.node == node)
    }

    /// This node's record for `node`, if it is a member.
    #[must_use]
    pub fn member(&self, node: NodeId) -> Option<&Member> {
        self.members.iter().find(|member| member.node == node)
    }
}

/// A member of this node's network, and how it is reachable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The member's node ID.
    pub node: NodeId,
    /// Which link this node's connection to this member travels on, or `None` when it holds no
    /// connection to it.
    ///
    /// A connection is the only thing that can tell how a link travels, so this reports the
    /// connection this node currently holds to that member — the one it dialled, or the one that
    /// member dialled to it — and `Some(route)` is which path that connection is using.
    ///
    /// `None` is the normal state, and it means one of two things: nothing has dialled this member
    /// since this node started, or the connection that last reached it ended — hung up after going
    /// unused, or failed to answer something. That is why a member that is offline is still listed,
    /// with no link to it.
    ///
    /// None of this is in the network record. It is what this run of the node holds, so a restart
    /// reports no links until something is dialled again.
    pub connection: Option<Route>,
}

/// How a link to another node travels.
///
/// Only a node can say which of these a member is on, because only a node has the connection,
/// which is why it reports a route rather than a yes or no: a [`Client::ping`] answer carries the
/// one the pong travelled on, and [`Client::network`] reports the one it is using for each member
/// it currently holds a connection to.
///
/// [`Client::ping`]: crate::Client::ping
/// [`Client::network`]: crate::Client::network
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Round-trip time: from the node sending the ping to that node receiving this pong.
    ///
    /// Measured by the node on its connection to the member, so it says nothing about the
    /// socket hop between that node and the command that asked. It includes the other node's
    /// handling time, so it measures the whole exchange, not just the path.
    pub rtt: Duration,
    /// The link this pong travelled on.
    ///
    /// An observation rather than a guess about the member: only a dial can tell whether it is
    /// reached directly or through a relay, and a ping is a dial.
    pub route: Route,
    /// Whether the connection this pong travelled on agreed its keys with X25519MLKEM768, the
    /// post-quantum key exchange.
    ///
    /// `false` for a member on noos 0.1.14 or earlier, which agrees them with X25519 alone, and
    /// for an answer from a local node too old to say.
    pub post_quantum: bool,
}
