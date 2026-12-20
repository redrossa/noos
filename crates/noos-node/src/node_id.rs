use std::{
    fmt::{self, Display},
    str::FromStr,
};

use iroh::EndpointId;

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(EndpointId);

impl NodeId {
    #[must_use]
    pub fn fmt_short(&self) -> impl Display + Copy + 'static {
        self.0.fmt_short()
    }

    #[cfg(test)]
    pub(crate) fn seeded(seed: u8) -> NodeId {
        NodeId::from(iroh::SecretKey::from_bytes(&[seed; 32]).public())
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
