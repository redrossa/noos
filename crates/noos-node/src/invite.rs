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

#[derive(Clone, PartialEq, Eq)]
pub struct Invite {
    endpoint: EndpointAddr,
    secret: [u8; Invite::SECRET_LEN],
}

impl Invite {
    pub const SECRET_LEN: usize = 32;

    #[must_use]
    pub fn new(endpoint: EndpointAddr, secret: [u8; Invite::SECRET_LEN]) -> Self {
        Self { endpoint, secret }
    }

    #[must_use]
    pub fn node_id(&self) -> NodeId {
        NodeId::from(self.endpoint.id)
    }

    #[must_use]
    pub fn endpoint_addr(&self) -> &EndpointAddr {
        &self.endpoint
    }

    pub fn ip_addrs(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.endpoint.ip_addrs().copied()
    }

    #[must_use]
    pub fn secret(&self) -> &[u8; Invite::SECRET_LEN] {
        &self.secret
    }
}

impl Debug for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invite")
            .field("endpoint", &self.endpoint)
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl Ticket for Invite {
    const KIND: &'static str = "noos1";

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

#[derive(Debug)]
pub(crate) struct InviteSlot {
    ttl: Duration,
    code: Mutex<Option<Code>>,
}

#[derive(Debug, Clone, Copy)]
struct Code {
    secret: [u8; Invite::SECRET_LEN],
    issued: Now,
}

#[derive(Debug, Clone, Copy)]
struct Now {
    mono: Instant,
    wall: SystemTime,
}

impl Now {
    fn read() -> Now {
        Now {
            mono: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    #[cfg(test)]
    fn after(&self, d: Duration) -> Now {
        Now {
            mono: self.mono + d,
            wall: self.wall + d,
        }
    }
}

impl InviteSlot {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            code: Mutex::new(None),
        }
    }

    pub(crate) fn issue(&self) -> [u8; Invite::SECRET_LEN] {
        self.issue_at(Now::read())
    }

    fn issue_at(&self, issued: Now) -> [u8; Invite::SECRET_LEN] {
        let mut secret = [0u8; Invite::SECRET_LEN];
        rand::rng().fill_bytes(&mut secret);

        *self.lock() = Some(Code { secret, issued });

        secret
    }

    pub(crate) fn retire(&self) {
        *self.lock() = None;
    }

    pub(crate) fn holds(&self, secret: &[u8]) -> bool {
        self.holds_at(secret, Now::read())
    }

    fn holds_at(&self, secret: &[u8], now: Now) -> bool {
        let code = self.lock();

        match code.as_ref() {
            Some(code) if code.secret == secret => !expired(code.issued, now, self.ttl),
            _ => false,
        }
    }

    pub(crate) fn redeem(&self, secret: &[u8]) -> bool {
        self.redeem_at(secret, Now::read())
    }

    fn redeem_at(&self, secret: &[u8], now: Now) -> bool {
        let mut slot = self.lock();

        match slot.as_ref() {
            Some(code) if code.secret != secret => false,
            Some(_) => {
                let code = slot.take().expect("the slot holds this code");
                !expired(code.issued, now, self.ttl)
            }
            None => false,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Code>> {
        self.code
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn expired(issued: Now, now: Now, ttl: Duration) -> bool {
    let asleep = now
        .mono
        .checked_duration_since(issued.mono)
        .is_some_and(|age| age > ttl);

    let wall = matches!(now.wall.duration_since(issued.wall), Ok(age) if age > ttl);

    asleep || wall
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const TTL: Duration = Duration::from_mins(10);

    const LATE: Duration = Duration::from_secs(10 * 60 + 1);

    const SUSPEND: Duration = Duration::from_hours(2);

    fn slot() -> InviteSlot {
        InviteSlot::new(TTL)
    }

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
