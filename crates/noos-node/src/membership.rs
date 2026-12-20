use std::collections::BTreeMap;

use iroh::EndpointAddr;

use crate::NodeId;

pub(crate) type Stamp = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Status {
    Joined,
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Change {
    pub(crate) stamp: Stamp,
    pub(crate) by: NodeId,
    pub(crate) status: Status,
}

#[cfg(test)]
impl Change {
    pub(crate) fn joined_by(by: NodeId) -> Change {
        Change {
            stamp: 1,
            by,
            status: Status::Joined,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Addr {
    pub(crate) stamp: Stamp,
    pub(crate) addr: EndpointAddr,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Entry {
    pub(crate) node: NodeId,
    pub(crate) addr: Addr,
    pub(crate) change: Change,
}

impl Entry {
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

    pub(crate) fn is_member(&self) -> bool {
        self.change.status == Status::Joined
    }

    pub(crate) fn newest_stamp(&self) -> Stamp {
        self.change.stamp.max(self.addr.stamp)
    }

    fn combine(self, other: Entry) -> Entry {
        debug_assert_eq!(self.node, other.node, "entries for different nodes");

        Entry {
            node: self.node,
            addr: self.addr.max(other.addr),
            change: self.change.max(other.change),
        }
    }
}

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

    use iroh::TransportAddr;

    use super::*;

    fn node(seed: u8) -> NodeId {
        NodeId::seeded(seed)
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

    fn entry(who: NodeId, status: Status, stamp: Stamp, by: NodeId) -> Entry {
        Entry {
            node: who,
            addr: addr(who, 1000, 0),
            change: Change { stamp, by, status },
        }
    }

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

    fn moved_entry() -> (NodeId, Entry) {
        let (a, c) = (node(1), node(3));
        let mut moved = entry(c, Status::Joined, 2, a);
        moved.addr = addr(c, 2000, 7);
        (c, moved)
    }

    #[test]
    fn the_address_and_the_change_are_merged_apart() {
        let (c, moved) = moved_entry();
        let left = entry(c, Status::Left, 5, c);

        let merged = merge(std::slice::from_ref(&moved), std::slice::from_ref(&left));

        assert_eq!(merged[0].change, left.change, "the leave is newer");
        assert_eq!(merged[0].addr, moved.addr, "the address is newer");
    }

    #[test]
    fn an_entry_reports_its_newest_stamp() {
        let (c, moved) = moved_entry();

        assert_eq!(moved.newest_stamp(), 7);
        assert_eq!(entry(c, Status::Left, 5, c).newest_stamp(), 5);
    }
}
