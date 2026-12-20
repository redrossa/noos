//! The ID of a node: its iroh public key.

use std::{
    fmt::{self, Display},
    str::FromStr,
};

use iroh::EndpointId;

use crate::Error;

/// A node's ID, which is its iroh [`EndpointId`]: an ed25519 public key.
///
/// Node IDs are how nodes address each other; iroh encrypts every connection to one, so
/// an ID is both the address and the key that proves identity.
///
/// [`Display`] writes 64 lowercase hex characters. [`FromStr`] reads that form,
/// and also the equivalent base32 form iroh accepts, and rejects anything else
/// with [`Error::InvalidNodeId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(EndpointId);

impl NodeId {
    /// Short friendly form of this ID, for logs and terminal output.
    ///
    /// Not a stable identifier: use [`Display`] for anything that must round-trip.
    #[must_use]
    pub fn fmt_short(&self) -> impl Display + Copy + 'static {
        self.0.fmt_short()
    }
}

impl Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.0, f)
    }
}

impl FromStr for NodeId {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        EndpointId::from_str(s)
            .map(Self)
            .map_err(|source| Error::InvalidNodeId {
                input: s.to_owned(),
                source,
            })
    }
}

impl From<EndpointId> for NodeId {
    fn from(id: EndpointId) -> Self {
        Self(id)
    }
}

impl From<NodeId> for EndpointId {
    fn from(id: NodeId) -> Self {
        id.0
    }
}

impl AsRef<[u8]> for NodeId {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}
