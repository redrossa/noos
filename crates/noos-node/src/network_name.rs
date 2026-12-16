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
//! passes on the name it has. A member on noos 0.1.37 or earlier neither learns it nor passes it
//! on, and nothing else changes for it.
//!
//! # Changes made apart
//!
//! Members that can't reach each other may each set or clear the name. Every member ends with the
//! change made last, so each change carries a [`NameChange::stamp`], and of two changes the one
//! with the higher stamp wins; of two with the same stamp, the one made by the greater node ID
//! ([`NameChange::newer`]). A clear is a change like any other, with no name.
//!
//! A stamp is the time the change was made, in milliseconds since the Unix epoch by the clock of
//! the node that made it, except that it is always above every stamp that node has seen
//! ([`next_stamp`]). So a change made later wins between nodes whose clocks agree, and a change
//! made by a node that had already seen another one wins over it, even when its clock is behind.
//!
//! ```text
//! A: "alpha" @1000 by A       B, offline, later: "beta" @2000 by B
//! they meet               ->  both "beta" @2000 by B
//! ```
//!
//! # What is kept
//!
//! The change a node holds is kept in its data folder across restarts, with the network it belongs
//! to. Leaving forgets it, and a node that then joins another network takes that network's name,
//! or none: the name it had is never given to the new network.

use std::{fmt, str::FromStr};

use crate::{Error, NodeId, Result};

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
    /// When the change was made: see [`next_stamp`].
    pub(crate) stamp: u64,
    /// The member that made it, which decides between changes with the same stamp.
    pub(crate) by: NodeId,
    /// The name it set, or `None` for a clear.
    pub(crate) name: Option<NetworkName>,
}

impl NameChange {
    /// Of `self` and `other`, the change every member ends with: the one with the higher stamp,
    /// and of two with the same stamp, the one made by the greater node ID. The same answer
    /// whichever of the two is `self`.
    ///
    /// Two changes with the same stamp and the same node can't be made, since a node stamps each
    /// change above the last; the merge still picks one the same way everywhere, the greater by
    /// [`NetworkName`]'s order, with a clear below any name.
    pub(crate) fn newer(self, other: NameChange) -> NameChange {
        use std::cmp::Ordering;

        match self.stamp.cmp(&other.stamp) {
            Ordering::Greater => self,
            Ordering::Less => other,
            Ordering::Equal => match self.by.cmp(&other.by) {
                Ordering::Greater => self,
                Ordering::Less => other,
                // Two changes with the same stamp and the same node can't be made; the merge
                // still picks one the same way everywhere, the greater name, a clear below any.
                Ordering::Equal => {
                    if self.name >= other.name {
                        self
                    } else {
                        other
                    }
                }
            },
        }
    }
}

/// The stamp a node gives a change it makes when its clock reads `now_ms`, in milliseconds since
/// the Unix epoch, and the highest stamp it has seen, of its own changes and every change it took
/// from a member, is `newest_seen`: `now_ms`, or `newest_seen + 1` when that is higher.
pub(crate) fn next_stamp(now_ms: u64, newest_seen: u64) -> u64 {
    now_ms.max(newest_seen.saturating_add(1))
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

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
            by,
            // Made directly, so these tests are of the merge alone, not of reading a name.
            name: name.map(|name| NetworkName(name.to_owned())),
        }
    }

    /// The later change wins, whichever node made it and whichever side it is on.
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

    /// A stamp is the clock, unless the node has seen a stamp at or past it: then one more than
    /// the newest it has seen, so a change made after seeing another wins over it.
    #[test]
    fn a_stamp_is_the_clock_kept_above_every_stamp_seen() {
        assert_eq!(next_stamp(1_000, 0), 1_000, "nothing seen");
        assert_eq!(next_stamp(1_000, 999), 1_000, "the clock is ahead");
        assert_eq!(next_stamp(1_000, 1_000), 1_001, "the clock is level");
        assert_eq!(next_stamp(1_000, 5_000), 5_001, "the clock is behind");
    }
}
