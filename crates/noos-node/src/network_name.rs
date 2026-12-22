use std::{
    fmt,
    str::FromStr,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use iroh::{EndpointId, endpoint::Connection, protocol::AcceptError};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::{
    Error, NetworkId, NodeId, Result,
    exchange::{Claim, Exchanged, Exchanger, Gens, accept_first},
    frame,
    membership::Change,
    network_store::NetworkStore,
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NetworkName(String);

impl NetworkName {
    pub const MAX_LEN: usize = 32;

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for NetworkName {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        crate::text::label(input, Self::MAX_LEN)
            .map(NetworkName)
            .ok_or_else(|| Error::InvalidNetworkName {
                input: input.to_owned(),
            })
    }
}

impl fmt::Display for NetworkName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NameChange {
    pub(crate) name: Option<NetworkName>,
    pub(crate) stamp: u64,
    pub(crate) by: NodeId,
}

impl NameChange {
    pub(crate) fn beats(&self, other: &NameChange) -> bool {
        (self.stamp, self.by) > (other.stamp, other.by)
    }
}

pub(crate) fn next_stamp(now_ms: u64, held: Option<&NameChange>) -> u64 {
    match held {
        Some(held) => now_ms.max(held.stamp.saturating_add(1)),
        None => now_ms,
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

pub(crate) const NETWORK_NAME_ALPN: &[u8] = b"noos/netname/1";

pub(crate) type NetworkNameHandler = Exchanger<NetworkNameStore>;

#[derive(Debug, Serialize, Deserialize)]
enum NetworkNameMessage {
    NetworkName {
        network: [u8; NetworkId::LEN],
        change: Option<WireChange>,
    },
    Answer {
        change: Option<WireChange>,
    },
}

impl Claim for NetworkNameMessage {
    fn claimed(&self) -> Option<[u8; NetworkId::LEN]> {
        match self {
            NetworkNameMessage::NetworkName { network, .. } => Some(*network),
            NetworkNameMessage::Answer { .. } => None,
        }
    }
}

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

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct JoinedName(Option<WireChange>);

impl JoinedName {
    pub(crate) fn held(store: &NetworkStore, accepted: NetworkId) -> Self {
        let held = store
            .network_name()
            .filter(|(network, _)| *network == accepted)
            .and_then(|(_, change)| change);
        Self(held.as_ref().map(WireChange::from))
    }

    pub(crate) fn none() -> Self {
        Self(None)
    }

    pub(crate) fn read(self) -> Option<NameChange> {
        self.0.and_then(WireChange::read)
    }
}

impl WireChange {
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

#[derive(Debug)]
pub(crate) struct NetworkNameStore {
    network: Arc<NetworkStore>,
    kept: Mutex<Kept>,
    changed: Notify,
    hold: Option<usize>,
}

#[derive(Debug, Default)]
struct Kept {
    gens: Gens,
    networks: Vec<NetworkId>,
}

impl NetworkNameStore {
    pub(crate) fn new(network: Arc<NetworkStore>) -> Self {
        Self {
            network,
            kept: Mutex::new(Kept::default()),
            changed: Notify::new(),
            hold: None,
        }
    }

    pub(crate) fn holding(self, hold: Option<usize>) -> Self {
        Self { hold, ..self }
    }

    fn holds(&self, network: NetworkId) -> bool {
        let Some(hold) = self.hold else {
            return false;
        };
        let mut kept = self.lock();
        if !kept.networks.contains(&network) {
            kept.networks.push(network);
        }
        hold.checked_sub(1)
            .and_then(|index| kept.networks.get(index))
            .is_some_and(|held| *held == network)
    }

    async fn hold(&self, network: NetworkId) {
        if self.holds(network) {
            std::future::pending::<()>().await;
        }
    }

    pub(crate) fn current(&self) -> Result<Option<NetworkName>> {
        match self.network.network_name() {
            Some((_, change)) => Ok(change.and_then(|change| change.name)),
            None => Err(Error::NotInNetwork),
        }
    }

    pub(crate) fn set(&self, name: Option<NetworkName>) -> Result<()> {
        self.network.set_network_name(name, now_ms())?;
        self.bump();
        Ok(())
    }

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

    fn held_for(&self, network: NetworkId) -> Option<NameChange> {
        self.network
            .network_name()
            .filter(|(id, _)| *id == network)
            .and_then(|(_, change)| change)
    }

    fn bump(&self) {
        self.lock().gens.bump();
        self.changed.notify_one();
    }

    fn generation(&self) -> u64 {
        self.lock().gens.generation()
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("network name lock")
    }
}

impl Exchanged for NetworkNameStore {
    const ALPN: &'static [u8] = NETWORK_NAME_ALPN;

    fn notify(&self) -> &Notify {
        &self.changed
    }

    fn gens<R>(&self, read: impl FnOnce(&mut Gens) -> R) -> R {
        read(&mut self.lock().gens)
    }

    async fn give(
        handler: &NetworkNameHandler,
        connection: &Connection,
        node: NodeId,
        network: NetworkId,
        join: Change,
    ) -> Option<()> {
        let names = &handler.store;
        names.hold(network).await;
        let held = names.held_for(network);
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

        names.take(network, node, join, theirs.clone());
        let generation = names.generation();
        if theirs == names.held_for(network) {
            names.mark_given(node, join, generation);
        }

        Some(())
    }

    async fn answer(
        handler: &NetworkNameHandler,
        connection: &Connection,
    ) -> Result<(), AcceptError> {
        let Some(mut accepted) = accept_first(connection).await else {
            return Ok(());
        };
        let Some((NetworkNameMessage::NetworkName { network, change }, join)) =
            accepted.admitted(&handler.network, connection).await?
        else {
            return Ok(());
        };
        let remote = accepted.remote;
        let names = &handler.store;
        let network = NetworkId::from_bytes(network);
        names.hold(network).await;
        let theirs = change.and_then(WireChange::read);
        names.take(network, remote, join, theirs.clone());

        let generation = names.generation();
        let held = names.held_for(network);
        frame::send(
            &mut accepted.send,
            &NetworkNameMessage::Answer {
                change: held.as_ref().map(WireChange::from),
            },
        )
        .await
        .map_err(AcceptError::from_err)?;
        accepted.send.finish()?;
        if theirs == held {
            names.mark_given(remote, join, generation);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(seed: u8) -> NodeId {
        NodeId::seeded(seed)
    }

    fn change(name: Option<&str>, stamp: u64, by: NodeId) -> NameChange {
        NameChange {
            name: name.map(|text| text.parse().expect("a valid name")),
            stamp,
            by,
        }
    }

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

    #[test]
    fn of_changes_with_the_same_stamp_the_greater_node_id_wins() {
        let (a, b) = (node(1), node(2));
        let (low, high) = if a < b { (a, b) } else { (b, a) };
        assert!(change(Some("x"), 1000, high).beats(&change(Some("y"), 1000, low)));
        assert!(!change(Some("y"), 1000, low).beats(&change(Some("x"), 1000, high)));
    }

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

    fn names_holding(hold: Option<usize>) -> (tempfile::TempDir, NetworkNameStore) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = NetworkStore::open(dir.path().join("network.json"), node(1)).expect("a record");
        (dir, NetworkNameStore::new(Arc::new(store)).holding(hold))
    }

    #[test]
    fn a_hold_holds_only_the_network_it_counts_to() {
        let (first, second) = (NetworkId::generate(), NetworkId::generate());
        let (_dir, names) = names_holding(Some(2));
        assert!(!names.holds(first), "the first network");
        assert!(names.holds(second), "the second network");
        assert!(!names.holds(first), "the first network, seen again");
        assert!(names.holds(second), "the second network, seen again");
        assert!(!names.holds(NetworkId::generate()), "a third network");

        let (_dir, names) = names_holding(None);
        assert!(!names.holds(first) && !names.holds(second), "no hold");
    }

    #[tokio::test]
    async fn an_exchange_in_a_held_network_waits_and_any_other_goes_on() {
        let brief = std::time::Duration::from_millis(100);
        let (first, second) = (NetworkId::generate(), NetworkId::generate());
        let (_dir, names) = names_holding(Some(2));
        assert!(tokio::time::timeout(brief, names.hold(first)).await.is_ok());
        assert!(
            tokio::time::timeout(brief, names.hold(second))
                .await
                .is_err(),
            "the second network's exchange waits"
        );
    }

    #[test]
    fn a_join_carries_a_change_unchanged_or_carries_none() {
        let made = change(Some("home"), 1234, node(4));
        let carried = JoinedName(Some(WireChange::from(&made)));
        assert_eq!(carried.read(), Some(made));
        assert_eq!(JoinedName::none().read(), None);
    }
}
