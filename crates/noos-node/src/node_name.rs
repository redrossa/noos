//! A node's name: the short name a person gives a node, or that it takes from its hostname, which
//! commands take in place of its 64-character node ID.
//!
//! # What a name is
//!
//! 1 to [`NodeName::MAX_LEN`] lowercase ASCII letters, digits and `-`, not starting or ending with
//! `-`, such as `forge` or `laptop-2`. A node ID is 64 characters, so the two can't be confused,
//! and a name never has a `:`, so `noos forward <NODE>:<NAME>` still tells the node from the socket
//! name.
//!
//! # Where a node's name comes from
//!
//! Until its owner sets one with `noos name <NAME>` or clears it with `noos name --clear`, a node's
//! name is its hostname as it is when the node starts, made into a name by
//! [`NodeName::from_hostname`]. A name set or cleared is kept in the node's data folder, so it
//! stays across restarts and the hostname doesn't come back.
//!
//! # Who knows it
//!
//! Every member learns a node's name, and each change to it, within 10 seconds while both run and
//! can reach each other, and a member that was offline learns it when it next reaches that node. A
//! member on noos 0.1.33 or earlier has no name, and gives and takes none: it is shown without one.
//!
//! Names are not unique: two nodes may have the same one. A command that takes a node by name
//! refuses a name more than one node in the network has.

use std::{fmt, str::FromStr};

use crate::{Error, NodeId, Result};

/// A node's name: 1 to [`MAX_LEN`](Self::MAX_LEN) lowercase ASCII letters, digits and `-`, not
/// starting or ending with `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeName(String);

impl NodeName {
    /// The longest a name may be, in characters.
    pub const MAX_LEN: usize = 32;

    /// The name, as it was given.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The name a node whose hostname is `hostname` has until its owner sets or clears one, or
    /// `None` when the hostname leaves nothing.
    ///
    /// The hostname in lowercase, with every character that isn't an ASCII letter, digit or `-`
    /// replaced by one `-`, cut to its first [`MAX_LEN`](Self::MAX_LEN) characters, and then with
    /// its leading and trailing `-` removed. So `My_Laptop.local` is `my-laptop-local`, and a
    /// hostname of `...`, or an empty one, gives no name.
    #[must_use]
    pub fn from_hostname(hostname: &str) -> Option<NodeName> {
        let made: String = hostname
            .to_lowercase()
            .chars()
            .map(|ch| {
                if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' {
                    ch
                } else {
                    '-'
                }
            })
            .take(Self::MAX_LEN)
            .collect();
        let trimmed = made.trim_matches('-');
        if trimmed.is_empty() {
            return None;
        }
        // A hostname is made of the characters a name takes, so what is left reads as one.
        trimmed.parse().ok()
    }
}

impl FromStr for NodeName {
    type Err = Error;

    /// 1 to [`MAX_LEN`](Self::MAX_LEN) lowercase ASCII letters, digits and `-`, not starting or
    /// ending with `-`; anything else is [`Error::InvalidNodeName`].
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let invalid = || Error::InvalidNodeName {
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
        Ok(NodeName(input.to_owned()))
    }
}

impl fmt::Display for NodeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A node and its name, as [`Client::names`](crate::Client::names) reports them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedNode {
    /// The node.
    pub node: NodeId,
    /// Its name.
    pub name: NodeName,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hostname is made a name by the rule the module gives, and the edges of the rule hold.
    #[test]
    fn a_hostname_is_made_a_name_and_a_name_reads_back() {
        assert_eq!(
            NodeName::from_hostname("My_Laptop.local").map(|name| name.to_string()),
            Some("my-laptop-local".to_owned())
        );
        assert_eq!(NodeName::from_hostname("..."), None);

        assert_eq!("forge".parse::<NodeName>().unwrap().as_str(), "forge");
        assert!(matches!(
            "Forge".parse::<NodeName>(),
            Err(Error::InvalidNodeName { input }) if input == "Forge"
        ));
    }
}
