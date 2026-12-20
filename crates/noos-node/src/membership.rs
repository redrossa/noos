//! Who is in a network, as changes that can be merged in any order.
//!
//! # The problem
//!
//! Members learn about joins and leaves at different times, and from different members. A
//! member that was offline while C left still holds C as a member, and when it syncs with a
//! member that saw the leave, the two copies disagree:
//!
//! ```text
//! A: {B, C left}     B: {A, C}      <- B missed C's leave
//! ```
//!
//! Without more information there is no way to tell "B missed a leave" from "A missed a
//! rejoin". So every join and leave carries a **stamp**: a number that says how late the
//! change was made.
//!
//! # Stamps
//!
//! Each node keeps a counter that only goes up (a *Lamport clock*: a counter that each node
//! moves past every stamp it hears about). A node records a change with the next value of
//! its counter, and moves its counter past every stamp it merges. So a change made by a node
//! that already knew about another change gets a higher stamp than that change.
//!
//! # The merge rule
//!
//! For each node ID, the change with the highest stamp wins. Two different nodes can give
//! changes the same stamp, so equal stamps are broken by the ID of the node that recorded
//! the change. A node is a member when its winning change is a [`Status::Joined`].
//!
//! ```text
//! A: C joined @3 by A     B: C left @5 by C
//! merge (either order)    C left @5 by C    -> C is not a member
//! ```
//!
//! Leaves are kept as entries (removal markers), not deleted. A deleted C would look like
//! "never heard of C" and the stale `C joined @3` would win at the next sync.
//!
//! The address a node is dialled on is merged the same way, with its own stamp, because an
//! address changes without any join or leave.
//!
//! Every comparison here is a maximum over a total order, which is what makes [`merge`]
//! give the same answer in any order and when repeated: syncs can then happen in any order,
//! any number of times.

use std::collections::BTreeMap;

use iroh::EndpointAddr;

use crate::NodeId;

/// A value of a node's counter, given to a change.
pub(crate) type Stamp = u64;

/// What a change did to a node's membership.
///
/// The order matters only for the impossible case of two changes with the same stamp and
/// the same recorder: a node never gives two changes one stamp, but the merge still has to
/// pick one the same way everywhere, and a leave is the safer pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Status {
    /// The node is a member from this change on.
    Joined,
    /// The node left. Kept as a removal marker for as long as the network exists.
    Left,
}

/// One join or leave, as some node recorded it.
///
/// Fields are compared in order, so the derived [`Ord`] is the merge rule: highest stamp,
/// then the recorder's ID, then the status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Change {
    /// When the change was made, on the counter of the node that recorded it.
    pub(crate) stamp: Stamp,
    /// The node that recorded the change, which breaks ties between equal stamps.
    pub(crate) by: NodeId,
    /// Joined or left.
    pub(crate) status: Status,
}

/// Where a node was last known to be dialable, and when that was learned.
///
/// Compared by stamp, then by the address itself, so two addresses learned with one stamp
/// are still picked the same way everywhere.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Addr {
    /// When this address was recorded.
    pub(crate) stamp: Stamp,
    /// The node's ID plus its direct addresses and relay.
    pub(crate) addr: EndpointAddr,
}

/// Everything a node knows about one other node of its network.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Entry {
    /// The node this entry is about.
    pub(crate) node: NodeId,
    /// Where it was last known to be dialable. Empty addresses still identify it.
    pub(crate) addr: Addr,
    /// Its latest join or leave.
    pub(crate) change: Change,
}

impl Entry {
    /// `addr`'s node joined at `stamp`, as `by` recorded it, and was dialable on `addr` then.
    pub(crate) fn joined(addr: EndpointAddr, stamp: Stamp, by: NodeId) -> Entry {
        Entry {
            node: NodeId::from(addr.id),
            addr: Addr { stamp, addr },
            change: Change {
                stamp,
                by,
                status: Status::Joined,
            },
        }
    }

    /// Whether this entry says the node is a member, rather than a node that left.
    pub(crate) fn is_member(&self) -> bool {
        self.change.status == Status::Joined
    }

    /// The highest stamp this entry carries, which a node merging it must move past.
    pub(crate) fn newest_stamp(&self) -> Stamp {
        self.change.stamp.max(self.addr.stamp)
    }

    /// This entry and `other`, about the same node, combined by the merge rule.
    fn combine(self, other: Entry) -> Entry {
        debug_assert_eq!(self.node, other.node, "entries for different nodes");

        Entry {
            node: self.node,
            addr: self.addr.max(other.addr),
            change: self.change.max(other.change),
        }
    }
}

/// `ours` and `theirs` combined: one entry per node ID, sorted by node ID, each keeping the
/// winning change and the newest address.
///
/// Pure: it decides nothing about which network the entries belong to or which node is
/// doing the merging. The caller checks the network and moves its counter.
pub(crate) fn merge(ours: &[Entry], theirs: &[Entry]) -> Vec<Entry> {
    let mut by_node: BTreeMap<NodeId, Entry> = BTreeMap::new();

    for entry in ours.iter().chain(theirs) {
        let merged = match by_node.remove(&entry.node) {
            Some(held) => held.combine(entry.clone()),
            None => entry.clone(),
        };
        by_node.insert(entry.node, merged);
    }

    by_node.into_values().collect()
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use iroh::{SecretKey, TransportAddr};

    use super::*;

    fn node(seed: u8) -> NodeId {
        NodeId::from(SecretKey::from_bytes(&[seed; 32]).public())
    }

    fn addr(node: NodeId, port: u16, stamp: Stamp) -> Addr {
        Addr {
            stamp,
            addr: EndpointAddr::from_parts(
                node.into(),
                [TransportAddr::Ip(SocketAddr::from((
                    Ipv4Addr::LOCALHOST,
                    port,
                )))],
            ),
        }
    }

    /// `who`, on port 1000 at stamp 0, with `status` at `stamp` recorded by `by`.
    fn entry(who: NodeId, status: Status, stamp: Stamp, by: NodeId) -> Entry {
        Entry {
            node: who,
            addr: addr(who, 1000, 0),
            change: Change { stamp, by, status },
        }
    }

    /// Three lists that overlap and disagree about the same nodes in every way the rule
    /// decides: stamps, recorders, statuses and addresses.
    fn three_lists() -> [Vec<Entry>; 3] {
        let (a, b, c, d) = (node(1), node(2), node(3), node(4));

        let mut moved = entry(c, Status::Joined, 2, a);
        moved.addr = addr(c, 2000, 6);

        [
            vec![
                entry(b, Status::Joined, 1, a),
                moved,
                entry(d, Status::Joined, 4, b),
            ],
            vec![
                entry(b, Status::Joined, 1, a),
                entry(c, Status::Left, 5, c),
                entry(d, Status::Left, 4, d),
            ],
            vec![
                entry(a, Status::Joined, 3, b),
                entry(d, Status::Joined, 4, a),
            ],
        ]
    }

    #[test]
    fn merge_gives_the_same_result_in_any_order() {
        let [x, y, _] = three_lists();

        assert_eq!(merge(&x, &y), merge(&y, &x), "commutative");
    }

    #[test]
    fn merge_gives_the_same_result_however_it_is_grouped() {
        let [x, y, z] = three_lists();

        assert_eq!(
            merge(&merge(&x, &y), &z),
            merge(&x, &merge(&y, &z)),
            "associative",
        );
    }

    #[test]
    fn merging_again_changes_nothing() {
        let [x, y, _] = three_lists();
        let once = merge(&x, &y);

        assert_eq!(merge(&x, &x), merge(&x, &[]), "idempotent on itself");
        assert_eq!(
            merge(&once, &y),
            once,
            "and repeating a sync changes nothing"
        );
    }

    #[test]
    fn merge_lists_each_node_once_sorted_by_id() {
        let [x, y, z] = three_lists();
        let merged = merge(&merge(&x, &y), &z);

        let ids: Vec<NodeId> = merged.iter().map(|entry| entry.node).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();

        assert_eq!(ids, sorted, "{merged:?}");
    }

    #[test]
    fn a_leave_beats_an_older_join() {
        let (a, c) = (node(1), node(3));
        let joined = entry(c, Status::Joined, 3, a);
        let left = entry(c, Status::Left, 5, c);

        let merged = merge(&[joined], std::slice::from_ref(&left));

        assert_eq!(merged, [left], "the newer leave wins");
        assert!(!merged[0].is_member(), "so C is not a member");
    }

    #[test]
    fn a_newer_join_beats_a_leave() {
        let (a, c) = (node(1), node(3));
        let left = entry(c, Status::Left, 5, c);
        let rejoined = entry(c, Status::Joined, 6, a);

        let merged = merge(&[left], std::slice::from_ref(&rejoined));

        assert_eq!(merged, [rejoined], "the newer join wins");
        assert!(merged[0].is_member(), "so C is a member again");
    }

    #[test]
    fn equal_stamps_are_broken_by_the_recording_node() {
        let (a, b, c) = (node(1), node(2), node(3));
        let (low, high) = if a < b { (a, b) } else { (b, a) };

        // The lower recorder holds the leave, which would win if status decided ties.
        let by_low = entry(c, Status::Left, 4, low);
        let by_high = entry(c, Status::Joined, 4, high);
        let expected = [by_high.clone()];

        assert_eq!(
            merge(
                std::slice::from_ref(&by_low),
                std::slice::from_ref(&by_high)
            ),
            expected,
            "the higher recorder ID wins a tie",
        );
        assert_eq!(
            merge(&[by_high], &[by_low]),
            expected,
            "whichever side it is on",
        );
    }

    #[test]
    fn the_newest_address_wins() {
        let (a, c) = (node(1), node(3));
        let mut old = entry(c, Status::Joined, 2, a);
        old.addr = addr(c, 1000, 2);
        let mut new = entry(c, Status::Joined, 2, a);
        new.addr = addr(c, 2000, 7);

        assert_eq!(merge(&[old.clone()], &[new.clone()])[0].addr, new.addr);
        assert_eq!(merge(&[new.clone()], &[old])[0].addr, new.addr);
    }

    /// The address and the change are separate: a node can move without joining again, and
    /// a leave learned from somewhere else does not lose the address this node had.
    #[test]
    fn the_address_and_the_change_are_merged_apart() {
        let (a, c) = (node(1), node(3));
        let mut moved = entry(c, Status::Joined, 2, a);
        moved.addr = addr(c, 2000, 7);
        let left = entry(c, Status::Left, 5, c);

        let merged = merge(&[moved.clone()], std::slice::from_ref(&left));

        assert_eq!(merged[0].change, left.change, "the leave is newer");
        assert_eq!(merged[0].addr, moved.addr, "the address is newer");
    }

    #[test]
    fn an_entry_reports_its_newest_stamp() {
        let (a, c) = (node(1), node(3));
        let mut moved = entry(c, Status::Joined, 2, a);
        moved.addr = addr(c, 2000, 7);

        assert_eq!(moved.newest_stamp(), 7);
        assert_eq!(entry(c, Status::Left, 5, c).newest_stamp(), 5);
    }
}
