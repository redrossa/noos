//! The Unix sockets a node offers its members, by name.

use std::{fmt, path::PathBuf, str::FromStr};

use crate::Error;

/// The name a node offers one of its Unix sockets under: what `noos expose` gives it and
/// `noos forward` asks for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SocketName(String);

impl SocketName {
    /// The longest a name may be, in characters.
    pub const MAX_LEN: usize = 32;

    /// The name, as it was given.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SocketName {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Ok(SocketName(input.to_owned()))
    }
}

impl fmt::Display for SocketName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One socket a node offers: the name it offers it under, and its path on that node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exposed {
    /// The name members ask for.
    pub name: SocketName,
    /// Where the socket is, absolute.
    pub path: PathBuf,
}
