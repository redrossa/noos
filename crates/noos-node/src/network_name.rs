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
//! and refuses both with [`Error::NotInNetwork`].
//!
//! # Which change wins
//!
//! A node holds one change: the latest setting or clearing of the name it knows of
//! ([`NameChange`]), with a stamp and the node that made it. Of two changes, the one with the
//! greater stamp wins, and of two with the same stamp, the one made by the greater node ID. A
//! clear is a change like any other, with no name.
//!
//! A node stamps a change with what its clock reads, in milliseconds since the Unix epoch, or one
//! above the stamp of the change it holds, when that is higher ([`next_stamp`]). So:
//!
//! - of changes made while members can't reach each other, the one made last by its maker's clock
//!   wins, as the stamps are those clocks;
//! - a change made after a node learned another always wins over it, even when the node's clock is
//!   behind the other's maker's: a rename on a device whose clock is slow isn't undone by the name
//!   it replaced.
//!
//! The one case where a stamp isn't its maker's clock is a node that learned a change stamped
//! ahead of its own clock, as from a device whose clock is fast: it stamps above that change, and
//! a change made apart from it is weighed against that stamp, not its clock.
//!
//! # Who knows it
//!
//! Every member learns the name, and each change to it, within 10 seconds while both run and can
//! reach each other. A node passes on the change it holds, whoever made it, so a member that was
//! offline, and a node that joins the network, learn it when they next reach any member that has
//! it. A member on noos 0.1.40 or earlier neither learns it nor passes it on, and nothing else
//! changes for it.
//!
//! # What is kept
//!
//! The change is kept in the network record ([`NetworkStore`]), beside the network it belongs to,
//! so it survives restarts and changes in the same write as the record: leaving forgets it with
//! the network, and a node that then joins another network takes that network's name, or none.
//!
//! # The protocol
//!
//! `noos/netname/1`, apart from the other protocols so that a node on noos 0.1.40 or earlier,
//! which doesn't speak it, simply refuses the dial:
//!
//! ```text
//! dialler                                  answerer
//! NetworkName { network, change }    ->    keeps it if newer, the dialler being a member, then
//!                                    <-    Answer { change }, the one it holds now
//! ```
//!
//! An answerer that isn't in the network the dialler claims, or doesn't count the dialler as a
//! member, closes the connection with a reason and sends nothing. Either side keeps a change only
//! while the other is a member by the join it was one by when the exchange began, checked in the
//! same step that keeps it.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    str::FromStr,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{Connection, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::Notify,
    task::JoinSet,
    time::{Instant, timeout},
};

use crate::{
    Error, NetworkId, NodeId, Result, frame,
    key_exchange::{self, Dialled},
    membership::Change,
    network_store::NetworkStore,
};

/// A network's name: 1 to [`MAX_LEN`](Self::MAX_LEN) lowercase ASCII letters, digits and `-`, not
/// starting or ending with `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NetworkName(String);

impl NetworkName {
    /// The longest a name may be, in characters.
    pub const MAX_LEN: usize = 32;

    /// The name, as it was given.
    #[must_use]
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

/// One setting or clearing of a network's name: see [which change wins](self#which-change-wins).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NameChange {
    /// The name it set, or `None` for a clear.
    pub(crate) name: Option<NetworkName>,
    /// Its stamp: [`next_stamp`].
    pub(crate) stamp: u64,
    /// The node that made it.
    pub(crate) by: NodeId,
}

impl NameChange {
    /// Whether `self` wins over `other`: a greater stamp, then a greater node ID. One node never
    /// makes two changes with one stamp, so two changes this can't order are one change.
    pub(crate) fn beats(&self, other: &NameChange) -> bool {
        (self.stamp, self.by) > (other.stamp, other.by)
    }
}

/// The stamp a node gives a change it makes while its clock reads `now_ms` and it holds `held`:
/// `now_ms`, or one above `held`'s stamp when that is higher.
pub(crate) fn next_stamp(now_ms: u64, held: Option<&NameChange>) -> u64 {
    match held {
        Some(held) => now_ms.max(held.stamp.saturating_add(1)),
        None => now_ms,
    }
}

/// What this node's clock reads, in milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// The ALPN members exchange the network's name on.
pub(crate) const NETWORK_NAME_ALPN: &[u8] = b"noos/netname/1";

/// How often a node looks for members it hasn't exchanged the current name with, when nothing
/// wakes it sooner.
const TICK: Duration = Duration::from_secs(1);

/// How long a node waits before dialling again a member it couldn't exchange the name with.
const RETRY: Duration = Duration::from_secs(2);

/// How long one exchange may take, the dial included.
const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

/// Why a node closed a network name connection: the dialler is not a member of its network.
const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

/// The reason sent with [`CLOSE_NOT_MEMBER`].
const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

/// Why a node hung up on an exchange: it is over.
const CLOSE_DONE: VarInt = VarInt::from_u32(0);

/// A message on `noos/netname/1`.
#[derive(Debug, Serialize, Deserialize)]
enum NetworkNameMessage {
    /// What the dialler sends: the network it claims to be a member of, and the change it holds,
    /// none when the network has no name.
    NetworkName {
        network: [u8; NetworkId::LEN],
        change: Option<WireChange>,
    },
    /// The change the answerer holds once it has kept the dialler's, if that was newer.
    Answer { change: Option<WireChange> },
}

/// A [`NameChange`] as it travels.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct WireChange {
    name: Option<String>,
    stamp: u64,
    by: [u8; 32],
}

impl From<&NameChange> for WireChange {
    fn from(change: &NameChange) -> Self {
        Self {
            name: change.name.as_ref().map(NetworkName::to_string),
            stamp: change.stamp,
            by: *EndpointId::from(change.by).as_bytes(),
        }
    }
}

impl WireChange {
    /// The change, or `None` when its name isn't a name or its node isn't a node ID.
    fn read(self) -> Option<NameChange> {
        let name = match self.name {
            Some(text) => Some(text.parse().ok()?),
            None => None,
        };
        let by = NodeId::from(EndpointId::from_bytes(&self.by).ok()?);
        Some(NameChange {
            name,
            stamp: self.stamp,
            by,
        })
    }
}

/// This node's network's name, held in the network record, and which members have the change it
/// holds now.
#[derive(Debug)]
pub(crate) struct NetworkNameStore {
    network: Arc<NetworkStore>,
    kept: Mutex<Kept>,
    /// Woken when the change this node holds changes, so every member is exchanged with again.
    changed: Notify,
}

#[derive(Debug, Default)]
struct Kept {
    /// Which member was exchanged with at which generation, under the join it was a member by.
    /// Not saved: a node that starts again exchanges with every member.
    given: HashMap<(NodeId, Change), u64>,
    /// Counts the changes this node took or made in this run.
    generation: u64,
}

impl NetworkNameStore {
    pub(crate) fn new(network: Arc<NetworkStore>) -> Self {
        Self {
            network,
            kept: Mutex::new(Kept::default()),
            changed: Notify::new(),
        }
    }

    /// This node's network's name, or `None` when it has none.
    ///
    /// Fails with [`Error::NotInNetwork`] when the node is in no network.
    pub(crate) fn current(&self) -> Result<Option<NetworkName>> {
        match self.network.network_name() {
            Some((_, change)) => Ok(change.and_then(|change| change.name)),
            None => Err(Error::NotInNetwork),
        }
    }

    /// Set the name to `name`, or clear it with `None`, as a change this node makes now.
    ///
    /// Fails with [`Error::NotInNetwork`] in no network, and with the record's error when it
    /// can't be saved: either way, nothing changed.
    pub(crate) fn set(&self, name: Option<NetworkName>) -> Result<()> {
        self.network.set_network_name(name, now_ms())?;
        self.bump();
        Ok(())
    }

    /// Keep `change`, which `from` gave for `network` while a member by `join`, if it is newer
    /// than the one held. `true` when it was kept.
    fn take(
        &self,
        network: NetworkId,
        from: NodeId,
        join: Change,
        change: Option<NameChange>,
    ) -> bool {
        let Some(change) = change else {
            return false;
        };
        let kept = self
            .network
            .take_network_name(network, from, join, change)
            .unwrap_or(false);
        if kept {
            self.bump();
        }
        kept
    }

    /// The change held for `network`, `None` both for no name and for another network.
    fn held_for(&self, network: NetworkId) -> Option<NameChange> {
        self.network
            .network_name()
            .filter(|(id, _)| *id == network)
            .and_then(|(_, change)| change)
    }

    fn bump(&self) {
        self.lock().generation += 1;
        self.changed.notify_one();
    }

    fn generation(&self) -> u64 {
        self.lock().generation
    }

    fn given(&self, node: NodeId, join: Change, generation: u64) -> bool {
        self.lock().given.get(&(node, join)) == Some(&generation)
    }

    fn mark_given(&self, node: NodeId, join: Change, generation: u64) {
        let mut kept = self.lock();
        let given = kept.given.entry((node, join)).or_default();
        *given = (*given).max(generation);
    }

    /// Forget what was given to nodes that aren't `members` by the join it was given under.
    fn prune(&self, members: &HashMap<NodeId, Change>) {
        self.lock()
            .given
            .retain(|(node, join), _| members.get(node) == Some(join));
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("network name lock")
    }
}

/// `noos/netname/1`, both ways: it answers members that give this node the name they hold, and it
/// gives the one this node holds to its members.
#[derive(Debug, Clone)]
pub(crate) struct NetworkNameHandler {
    network: Arc<NetworkStore>,
    names: Arc<NetworkNameStore>,
    endpoint: Endpoint,
    /// The members `endpoint` has dialled: see [`key_exchange::connect`].
    dialled: Dialled,
}

impl NetworkNameHandler {
    pub(crate) fn new(
        network: Arc<NetworkStore>,
        names: Arc<NetworkNameStore>,
        endpoint: Endpoint,
        dialled: Dialled,
    ) -> Self {
        Self {
            network,
            names,
            endpoint,
            dialled,
        }
    }

    /// Exchange the name with every member that may not have the change this node holds, for as
    /// long as this node runs.
    pub(crate) async fn share(self) {
        let mut attempts: JoinSet<(NodeId, bool)> = JoinSet::new();
        let mut dialling: HashSet<NodeId> = HashSet::new();
        let mut not_before: HashMap<NodeId, Instant> = HashMap::new();

        loop {
            while let Some(done) = attempts.try_join_next() {
                match done {
                    Ok((node, exchanged)) => {
                        dialling.remove(&node);
                        if !exchanged {
                            not_before.insert(node, Instant::now() + RETRY);
                        }
                    }
                    Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
                    Err(_) => {}
                }
            }

            let members = self.network.members_with_joins();
            let joins: HashMap<NodeId, Change> = members
                .iter()
                .map(|(addr, join)| (NodeId::from(addr.id), *join))
                .collect();
            self.names.prune(&joins);
            not_before.retain(|node, _| joins.contains_key(node));

            let now = Instant::now();
            let generation = self.names.generation();
            for (addr, join) in members {
                let node = NodeId::from(addr.id);
                let waiting = not_before.get(&node).is_some_and(|at| *at > now);
                if waiting || dialling.contains(&node) || self.names.given(node, join, generation) {
                    continue;
                }

                dialling.insert(node);
                let me = self.clone();
                attempts.spawn(async move {
                    let exchanged = timeout(EXCHANGE_LIMIT, me.exchange(addr, join))
                        .await
                        .is_ok_and(|done| done.is_some());
                    (node, exchanged)
                });
            }

            // An exchange that ends is seen at the next tick, and a change to the name straight
            // away.
            tokio::select! {
                () = tokio::time::sleep(TICK) => (),
                () = self.names.changed.notified() => (),
            }
        }
    }

    /// Dial `member`, a member by `join`, and exchange the name with it. `None` when that didn't
    /// finish.
    async fn exchange(&self, member: EndpointAddr, join: Change) -> Option<()> {
        let node = NodeId::from(member.id);
        let network = self.network.network_id()?;

        let connection =
            key_exchange::connect(&self.endpoint, &self.dialled, member, NETWORK_NAME_ALPN)
                .await
                .ok()?;
        let done = self.give(&connection, node, network, join).await;
        connection.close(CLOSE_DONE, b"done");

        done
    }

    /// The dialler's half of [the protocol](self#the-protocol).
    async fn give(
        &self,
        connection: &Connection,
        node: NodeId,
        network: NetworkId,
        join: Change,
    ) -> Option<()> {
        let held = self.names.held_for(network);
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        let message = NetworkNameMessage::NetworkName {
            network: *network.as_bytes(),
            change: held.as_ref().map(WireChange::from),
        };
        frame::send(&mut send, &message).await.ok()?;
        send.finish().ok()?;

        let Some(NetworkNameMessage::Answer { change }) = frame::recv(&mut recv).await.ok()? else {
            return None;
        };
        let theirs = change.and_then(WireChange::read);

        // Kept only while the answerer is still a member by the same join, which the record
        // checks as it keeps it.
        self.names.take(network, node, join, theirs.clone());
        // The member has the change this node holds now when it answered with that very change.
        let generation = self.names.generation();
        if theirs == self.names.held_for(network) {
            self.names.mark_given(node, join, generation);
        }

        Some(())
    }

    /// The answerer's half of [the protocol](self#the-protocol).
    async fn answer(&self, connection: &Connection) -> Result<(), AcceptError> {
        let remote = NodeId::from(connection.remote_id());

        let Ok((mut send, mut recv)) = connection.accept_bi().await else {
            return Ok(());
        };
        let message = frame::recv(&mut recv)
            .await
            .map_err(AcceptError::from_err)?;
        let Some(NetworkNameMessage::NetworkName { network, change }) = message else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };

        let network = NetworkId::from_bytes(network);
        let same_network = self.network.network_id() == Some(network);
        let join = self.network.membership(remote).filter(|_| same_network);
        let Some(join) = join else {
            connection.close(CLOSE_NOT_MEMBER, NOT_MEMBER_REASON);
            return Ok(());
        };
        let theirs = change.and_then(WireChange::read);
        self.names.take(network, remote, join, theirs.clone());

        let generation = self.names.generation();
        let held = self.names.held_for(network);
        frame::send(
            &mut send,
            &NetworkNameMessage::Answer {
                change: held.as_ref().map(WireChange::from),
            },
        )
        .await
        .map_err(AcceptError::from_err)?;
        send.finish()?;
        // An answer sent may still be lost: only a dialler that gave the very change held here
        // is known to have it.
        if theirs == held {
            self.names.mark_given(remote, join, generation);
        }

        Ok(())
    }
}

impl ProtocolHandler for NetworkNameHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let answered = timeout(EXCHANGE_LIMIT, self.answer(&connection)).await;
        if let Ok(Err(err)) = answered {
            return Err(err);
        }

        // Held until the dialler hangs up, which it does once it has the answer: closing first
        // is how an answer that was sent turns into one that never arrived.
        let _ = timeout(EXCHANGE_LIMIT, connection.closed()).await;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(seed: u8) -> NodeId {
        NodeId::from(iroh::SecretKey::from_bytes(&[seed; 32]).public())
    }

    fn change(name: Option<&str>, stamp: u64, by: NodeId) -> NameChange {
        NameChange {
            name: name.map(|text| text.parse().expect("a valid name")),
            stamp,
            by,
        }
    }

    /// Of two changes, the greater stamp wins, whichever node made it and whatever it set.
    #[test]
    fn the_change_with_the_greater_stamp_wins() {
        let (a, b) = (node(1), node(2));
        let (low, high) = if a < b { (a, b) } else { (b, a) };
        assert!(change(Some("late"), 2000, low).beats(&change(Some("early"), 1000, high)));
        assert!(!change(Some("early"), 1000, high).beats(&change(Some("late"), 2000, low)));
        assert!(
            change(None, 2000, low).beats(&change(Some("named"), 1000, high)),
            "a clear too"
        );
    }

    /// Of two changes with the same stamp, the one made by the greater node ID wins.
    #[test]
    fn of_changes_with_the_same_stamp_the_greater_node_id_wins() {
        let (a, b) = (node(1), node(2));
        let (low, high) = if a < b { (a, b) } else { (b, a) };
        assert!(change(Some("x"), 1000, high).beats(&change(Some("y"), 1000, low)));
        assert!(!change(Some("y"), 1000, low).beats(&change(Some("x"), 1000, high)));
    }

    /// A change is stamped with its maker's clock, or above the change it replaces when that is
    /// ahead of the clock, so a change made after learning another always wins over it.
    #[test]
    fn a_stamp_is_the_clock_kept_above_the_change_held() {
        let other = node(9);
        assert_eq!(next_stamp(5000, None), 5000);
        assert_eq!(
            next_stamp(5000, Some(&change(Some("x"), 4000, other))),
            5000
        );
        let ahead = change(Some("x"), 9000, other);
        let stamp = next_stamp(5000, Some(&ahead));
        assert_eq!(stamp, 9001);
        assert!(change(Some("mine"), stamp, node(1)).beats(&ahead));
    }

    /// A change travels as it was made, and one whose name isn't a name is nothing to keep.
    #[test]
    fn a_change_travels_unchanged_and_a_bad_one_is_dropped() {
        let made = change(Some("reno"), 1234, node(3));
        assert_eq!(WireChange::from(&made).read(), Some(made.clone()));
        let cleared = change(None, 1234, node(3));
        assert_eq!(WireChange::from(&cleared).read(), Some(cleared));
        let mut bad = WireChange::from(&made);
        bad.name = Some("Not A Name".to_owned());
        assert_eq!(bad.read(), None);
    }
}
