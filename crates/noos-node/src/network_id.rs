//! The ID of a network: the random token every member of it stores.

use std::{
    fmt::{self, Display},
    str::FromStr,
};

use rand::Rng;

use crate::Error;

/// A network's ID.
///
/// Every member of a network stores the same ID, and it is what membership belongs to.
/// Two members merge their member lists only when their network IDs match, so a node
/// can never be pulled into someone else's network by a stray announcement, and the
/// same node ID can be a member of a different network in a different store.
///
/// Unlike a [`NodeId`], this is not a key: nothing is signed with it. iroh
/// authenticates each node by its own key, and a network ID only names which member
/// list a record belongs to. A node generates one when its first invite is accepted,
/// and forgets it on `noos leave`.
///
/// [`Display`] writes 32 lowercase hex characters ([`NetworkId::LEN`] bytes).
/// [`FromStr`] reads hex in either case and rejects anything else with
/// [`Error::InvalidNetworkId`].
///
/// [`NodeId`]: crate::NodeId
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NetworkId([u8; NetworkId::LEN]);

impl NetworkId {
    /// Length in bytes of a network ID.
    pub const LEN: usize = 16;

    /// A network ID from its exact bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// The ID's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// A new network ID, for the network a node forms with its first accepted
    /// invite.
    ///
    /// [`NetworkId::LEN`] bytes from `rand`, pinned in the workspace and the same source
    /// invite secrets come from: a cryptographically secure generator seeded from the OS.
    ///
    /// It must never be reused. The ID is the only thing that says two member records
    /// belong to the same network, so a network that reused an older ID would inherit
    /// that network's members and everything they trust.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; Self::LEN];
        rand::rng().fill_bytes(&mut bytes);

        Self(bytes)
    }

    /// Short friendly form: the first eight hex characters.
    ///
    /// Not a stable identifier: two networks can share it. Use [`Display`] for
    /// anything that must round-trip or be compared.
    #[must_use]
    pub fn fmt_short(&self) -> String {
        self.to_string()[..8].to_owned()
    }
}

impl Display for NetworkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for NetworkId {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Rejects the wrong length and anything that is not hex. Non-ASCII input is
        // longer in bytes than in characters, so it fails here too.
        if s.len() != Self::LEN * 2 || !s.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::InvalidNetworkId {
                input: s.to_owned(),
            });
        }

        let mut bytes = [0u8; Self::LEN];
        for (byte, pair) in bytes.iter_mut().zip(s.as_bytes().chunks(2)) {
            *byte = (hex_value(pair[0]) << 4) | hex_value(pair[1]);
        }
        Ok(Self(bytes))
    }
}

/// The value of a hex digit.
///
/// Only called after the whole input was checked to be ASCII hex, so a digit, or a
/// letter in either case, is all that is left.
fn hex_value(byte: u8) -> u8 {
    if byte.is_ascii_digit() {
        byte - b'0'
    } else {
        (byte | 0x20) - b'a' + 10
    }
}
