//! Invites: the ticket one node hands another to join its network.

use std::{
    fmt::{self, Debug, Display},
    net::SocketAddr,
    str::FromStr,
    sync::Mutex,
    time::{Duration, SystemTime},
};

use iroh::EndpointAddr;
use iroh_tickets::{ParseError, Ticket, endpoint::EndpointTicket};
use rand::Rng;
use tokio::time::Instant;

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
/// An invite is single-use and it expires. Presenting the secret correctly uses the
/// invite up, even if the join that presented it then fails, and presenting it a second
/// time is rejected, so a leaked or old ticket cannot enroll anyone. A node keeps one
/// invite at a time, for [`Config::invite_ttl`](crate::Config::invite_ttl) (10 minutes):
/// issuing a new one retires the code in the slot, and a node restart invalidates
/// whatever its predecessor issued, because a code is held in memory only.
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
    #[must_use]
    pub fn new(endpoint: EndpointAddr, secret: [u8; Invite::SECRET_LEN]) -> Self {
        Self { endpoint, secret }
    }

    /// The node to dial and join.
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        NodeId::from(self.endpoint.id)
    }

    /// The inviter's address: node ID plus known relay and direct addresses.
    #[must_use]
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
    #[must_use]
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

/// The one invite a node may still accept, held in its memory only.
///
/// # One code at a time
///
/// [`issue`](Self::issue) puts a new code in the slot and retires the one that was
/// there, so the code an earlier `noos invite` printed stops working at that moment.
/// Only the code in the slot redeems, which is what keeps a copied, old, or leaked ticket
/// from enrolling anyone after the node has moved on.
///
/// The slot is never written to disk and never logged. That is also what makes a restart
/// invalidate a code: a node started again has no record of what its predecessor issued.
///
/// # Expiry, without a timer
///
/// Nothing runs in the background here: a code's age is measured when it is presented,
/// and a code older than the TTL is refused and drops out of the slot. Both clocks are
/// recorded at issue because neither is enough on its own:
///
/// - the monotonic clock never runs backwards, but on Linux it stops while the machine
///   is suspended, so a code issued before a two-hour laptop sleep still looks seconds
///   old afterwards;
/// - the wall clock keeps counting through a sleep, but setting the clock or a time
///   correction can move it in either direction.
///
/// So a code is expired when *either* clock says its TTL has passed: the wall clock
/// catches a long sleep, and the monotonic clock means a wall clock moved backwards
/// cannot hand a code more time.
#[derive(Debug)]
pub(crate) struct InviteSlot {
    /// How long a code in this slot stays valid.
    ttl: Duration,
    /// The code in the slot, if any.
    code: Mutex<Option<Code>>,
}

/// The code in the slot: its secret, and both clocks as they read when it was issued.
#[derive(Debug, Clone, Copy)]
struct Code {
    secret: [u8; Invite::SECRET_LEN],
    issued: Now,
}

/// Both clocks, read at one moment.
#[derive(Debug, Clone, Copy)]
struct Now {
    /// The monotonic clock: never backwards, and stopped while the machine sleeps.
    mono: Instant,
    /// The wall clock: keeps counting through a sleep, and can be moved either way by
    /// whoever sets it.
    wall: SystemTime,
}

impl Now {
    /// Both clocks, as they read right now.
    fn read() -> Now {
        Now {
            mono: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    /// This moment, `d` later on both clocks.
    ///
    /// Only the expiry tests use it: a node always measures a code against the clocks it
    /// reads for real.
    #[cfg(test)]
    fn after(&self, d: Duration) -> Now {
        Now {
            mono: self.mono + d,
            wall: self.wall + d,
        }
    }
}

impl InviteSlot {
    /// An empty slot whose codes last `ttl`.
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            code: Mutex::new(None),
        }
    }

    /// Put a new one-time code in the slot, retiring whatever was there.
    ///
    /// Returns its secret, to put in an [`Invite`].
    pub(crate) fn issue(&self) -> [u8; Invite::SECRET_LEN] {
        self.issue_at(Now::read())
    }

    /// [`issue`](Self::issue), issued at `issued` on both clocks.
    ///
    /// A test fixes the clocks this way to check a code's expiry without waiting for it.
    fn issue_at(&self, issued: Now) -> [u8; Invite::SECRET_LEN] {
        let mut secret = [0u8; Invite::SECRET_LEN];
        rand::rng().fill_bytes(&mut secret);

        *self.lock() = Some(Code { secret, issued });

        secret
    }

    /// Empty the slot, so no code issued before now is accepted: what leaving does.
    pub(crate) fn retire(&self) {
        *self.lock() = None;
    }

    /// Whether this slot still accepts `secret`, without spending it.
    pub(crate) fn holds(&self, secret: &[u8]) -> bool {
        self.holds_at(secret, Now::read())
    }

    /// [`holds`](Self::holds) at a moment of both clocks.
    fn holds_at(&self, secret: &[u8], now: Now) -> bool {
        let code = self.lock();

        match code.as_ref() {
            Some(code) if code.secret == secret => !expired(code.issued, now, self.ttl),
            _ => false,
        }
    }

    /// Use up the code `secret` names, so it enrolls exactly one node.
    ///
    /// `true` means this call took it: the secret was the code in the slot, it is not in
    /// the slot any more, and it had not expired. `false` means it was never issued, was
    /// retired by a newer invite, had expired, or was already used, and nothing that
    /// *was* in the slot was spent by the call.
    ///
    /// A refusal therefore costs the real code nothing, which is what lets a node answer a
    /// guess as ordinary as it answers an expired code.
    pub(crate) fn redeem(&self, secret: &[u8]) -> bool {
        self.redeem_at(secret, Now::read())
    }

    /// [`redeem`](Self::redeem) at a moment of both clocks.
    fn redeem_at(&self, secret: &[u8], now: Now) -> bool {
        let mut slot = self.lock();

        match slot.as_ref() {
            // Not this node's current code: never issued, retired, or already spent.
            // Whatever is in the slot stays there, because a stranger's guess must not
            // spend it.
            Some(code) if code.secret != secret => false,
            // This is the code, so it is spent either way: a code presented after its
            // TTL is refused *and* dropped, rather than kept for another try.
            Some(_) => {
                let code = slot.take().expect("the slot holds this code");
                !expired(code.issued, now, self.ttl)
            }
            None => false,
        }
    }

    /// Take the slot, tolerating a lock poisoned by a panic in someone else's code: the
    /// slot itself is not something a panic can leave half-written.
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Code>> {
        self.code
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Whether the code issued at `issued` is past `ttl` at `now`, on either clock.
fn expired(issued: Now, now: Now, ttl: Duration) -> bool {
    // The monotonic clock is the one that normally decides. `None` would mean it ran
    // backwards, which cannot happen, and does not make a code older either way.
    let asleep = now
        .mono
        .checked_duration_since(issued.mono)
        .is_some_and(|age| age > ttl);

    // The wall clock keeps running while the machine sleeps, which is what catches a code
    // issued before one. `Err` means it ran backwards, which is not extra validity.
    let wall = matches!(now.wall.duration_since(issued.wall), Ok(age) if age > ttl);

    asleep || wall
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// The code lifetime these tests give their slot: what a real node uses, so the
    /// assertions read as "10 minutes".
    const TTL: Duration = Duration::from_mins(10);

    /// A moment past the TTL.
    const LATE: Duration = Duration::from_secs(10 * 60 + 1);

    /// A laptop asleep for two hours.
    const SUSPEND: Duration = Duration::from_hours(2);

    /// A slot that expires codes the way a real node does.
    fn slot() -> InviteSlot {
        InviteSlot::new(TTL)
    }

    /// A secret no slot was ever given.
    fn strangers_secret() -> [u8; Invite::SECRET_LEN] {
        let mut secret = [0u8; Invite::SECRET_LEN];
        rand::rng().fill_bytes(&mut secret);
        secret
    }

    #[test]
    fn the_right_secret_redeems_once() {
        let slot = slot();
        let secret = slot.issue();

        assert!(slot.redeem(&secret), "the first redeem takes it");
        assert!(!slot.holds(&secret), "a redeemed code is out of the slot");
        assert!(
            !slot.redeem(&secret),
            "a code that was used enrolls nobody a second time",
        );
    }

    /// Retiring empties the slot: the code it held is refused, and a code issued after it
    /// works as usual.
    #[test]
    fn a_retired_code_is_refused() {
        let slot = slot();
        let secret = slot.issue();

        slot.retire();

        assert!(!slot.holds(&secret), "retired");
        assert!(!slot.redeem(&secret), "and enrolls nobody");
        let next = slot.issue();
        assert!(slot.redeem(&next), "a new code still works");
    }

    #[test]
    fn a_wrong_secret_is_refused_and_keeps_the_code() {
        let slot = slot();
        let secret = slot.issue();

        assert!(
            !slot.redeem(&strangers_secret()),
            "a secret this node never issued is refused",
        );
        assert!(
            slot.holds(&secret),
            "a stranger's guess must not spend the real code",
        );
        assert!(slot.redeem(&secret), "so the real code still works");
    }

    #[test]
    fn a_new_invite_invalidates_the_previous_code() {
        let slot = slot();
        let first = slot.issue();
        let second = slot.issue();

        assert_ne!(first, second, "each invite gets its own secret");
        assert!(!slot.holds(&first), "only one code is valid at a time");
        assert!(!slot.redeem(&first), "so the replaced code enrolls nobody");
        assert!(slot.holds(&second), "the new code is the valid one");
        assert!(slot.redeem(&second));
    }

    #[test]
    fn a_code_expires_once_its_ttl_has_passed() {
        let slot = slot();
        let issued = Now::read();
        let secret = slot.issue_at(issued);

        assert!(
            slot.holds_at(&secret, issued.after(Duration::from_mins(9))),
            "nine minutes in, the code is still valid",
        );
        assert!(
            !slot.holds_at(&secret, issued.after(LATE)),
            "past ten minutes it is not",
        );
        assert!(
            !slot.redeem_at(&secret, issued.after(LATE)),
            "and presenting it enrolls nobody",
        );
        assert!(!slot.holds(&secret), "presenting it emptied the slot");
    }

    #[test]
    fn a_suspend_does_not_let_a_code_outlive_its_ttl() {
        let slot = slot();
        let issued = Now::read();
        let secret = slot.issue_at(issued);

        // Two hours pass on the wall clock while the monotonic clock, which stops while
        // the machine is suspended, barely moved. Read on the monotonic clock alone,
        // this code looks seconds old.
        let woke = Now {
            wall: issued.wall + SUSPEND,
            ..issued
        };

        assert!(
            !slot.holds_at(&secret, woke),
            "the code expired while the machine slept",
        );
        assert!(
            !slot.redeem_at(&secret, woke),
            "and it enrolls nobody after waking",
        );
    }

    #[test]
    fn a_wall_clock_that_went_backwards_does_not_extend_validity() {
        let slot = slot();
        let issued = Now::read();
        let secret = slot.issue_at(issued);

        // Someone set the clock back two hours, so this code's wall age reads as
        // negative, while the monotonic clock says its TTL has long passed.
        let late = issued.after(LATE);
        let moved_back = Now {
            mono: late.mono,
            wall: issued.wall - SUSPEND,
        };

        assert!(
            !slot.holds_at(&secret, moved_back),
            "a clock moved backwards is not extra time for a code",
        );
        assert!(
            !slot.redeem_at(&secret, moved_back),
            "and presenting it enrolls nobody",
        );
    }

    #[test]
    fn an_empty_slot_accepts_nothing() {
        let slot = slot();
        let stranger = strangers_secret();

        assert!(!slot.holds(&stranger));
        assert!(!slot.redeem(&stranger), "nothing is in the slot to take");
        assert!(
            !slot.redeem_at(&stranger, Now::read().after(LATE)),
            "not even after its supposed lifetime",
        );
    }
}
