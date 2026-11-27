//! Invites: the ticket one node hands another to join its network.

use std::{
    fmt::{self, Debug, Display},
    net::SocketAddr,
    str::FromStr,
};

use iroh::EndpointAddr;
use iroh_tickets::{ParseError, Ticket, endpoint::EndpointTicket};

use crate::{Error, NodeId};

/// An invite to join a node's network, as printed by `noos invite`.
///
/// Any member of a network may invite, not only the node that formed it.
///
/// An invite holds:
/// - the inviter's [`EndpointAddr`]: its [`NodeId`] plus the addresses it is
///   reachable on, so the joiner knows what to dial;
/// - a one-time secret: the joiner presents it after connecting, which is how the
///   inviter knows this is the node it invited and not some stranger that found
///   the ticket.
///
/// An invite is single-use. Presenting it a second time is rejected, so a leaked
/// or old ticket cannot enroll anyone.
///
/// It carries no network ID on purpose: the joiner learns that from the inviter, so
/// a node in no network can be invited and start a new network with its inviter.
///
/// [`Display`] and [`FromStr`] round-trip the canonical ticket form from
/// [`iroh_tickets`]: the lowercase kind prefix `noos1` followed by unpadded base32
/// of the ticket bytes.
///
/// [`Debug`] shows the endpoint address and `<redacted>` instead of the secret, so
/// an invite can appear in a log or a panic message without handing out its
/// contents.
///
/// [`EndpointAddr`]: iroh::EndpointAddr
#[derive(Clone, PartialEq, Eq)]
pub struct Invite {
    endpoint: EndpointAddr,
    secret: [u8; Invite::SECRET_LEN],
}

impl Invite {
    /// Length in bytes of the one-time secret an invite carries.
    pub const SECRET_LEN: usize = 32;

    /// An invite for `endpoint`, presented with `secret` on join.
    ///
    /// A node builds its own invites from its own [`Endpoint::addr`]; this is
    /// public so tests and embedders can build an invite without a running node.
    ///
    /// [`Endpoint::addr`]: iroh::Endpoint::addr
    pub fn new(endpoint: EndpointAddr, secret: [u8; Invite::SECRET_LEN]) -> Self {
        Self { endpoint, secret }
    }

    /// The node to dial and join.
    pub fn node_id(&self) -> NodeId {
        NodeId::from(self.endpoint.id)
    }

    /// The inviter's address: node ID plus known relay and direct addresses.
    pub fn endpoint_addr(&self) -> &EndpointAddr {
        &self.endpoint
    }

    /// Direct (non-relay) addresses the inviter can be dialed on, if any.
    pub fn ip_addrs(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.endpoint.ip_addrs().copied()
    }

    /// The one-time secret the inviter checks on join.
    ///
    /// Not a secret from whoever holds the invite: the ticket string already
    /// contains it. It is secret from everyone else, which is why an invite is
    /// handed over out of band instead of published.
    pub fn secret(&self) -> &[u8; Invite::SECRET_LEN] {
        &self.secret
    }
}

/// Shows the inviter's address and redacts the secret.
///
/// A derived `Debug` would print the secret bytes, and anyone logging an invite would
/// enroll whoever read the log.
impl Debug for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invite")
            .field("endpoint", &self.endpoint)
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl Ticket for Invite {
    /// Kind prefix of noos invites in their string form.
    const KIND: &'static str = "noos1";

    /// Ticket bytes: the secret, then an [`EndpointTicket`] for the inviter.
    fn encode_bytes(&self) -> Vec<u8> {
        let mut bytes = self.secret.to_vec();
        bytes.extend(EndpointTicket::new(self.endpoint.clone()).encode_bytes());
        bytes
    }

    fn decode_bytes(bytes: &[u8]) -> Result<Self, ParseError> {
        let Some((secret, endpoint)) = bytes.split_at_checked(Invite::SECRET_LEN) else {
            return Err(ParseError::verification_failed(
                "invite is too short to hold a secret",
            ));
        };
        let endpoint = EndpointTicket::decode_bytes(endpoint)?
            .endpoint_addr()
            .clone();
        let secret = secret
            .try_into()
            .expect("split_at_checked returned Invite::SECRET_LEN bytes");
        Ok(Self { endpoint, secret })
    }
}

impl Display for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&Ticket::encode_string(self))
    }
}

impl FromStr for Invite {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Ticket::decode_string(s)?)
    }
}
