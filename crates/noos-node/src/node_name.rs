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
    pub fn from_hostname(hostname: &str) -> Option<NodeName> {
        let _ = hostname;
        todo!("make a node name out of a hostname")
    }
}

impl FromStr for NodeName {
    type Err = Error;

    /// 1 to [`MAX_LEN`](Self::MAX_LEN) lowercase ASCII letters, digits and `-`, not starting or
    /// ending with `-`; anything else is [`Error::InvalidNodeName`].
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let _ = input;
        todo!("check a node name")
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
