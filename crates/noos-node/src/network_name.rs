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

const TICK: Duration = Duration::from_secs(1);

const RETRY: Duration = Duration::from_secs(2);

const EXCHANGE_LIMIT: Duration = Duration::from_secs(4);

const CLOSE_NOT_MEMBER: VarInt = VarInt::from_u32(1);

const NOT_MEMBER_REASON: &[u8] = b"not a member of this node's network";

const CLOSE_DONE: VarInt = VarInt::from_u32(0);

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
}

#[derive(Debug, Default)]
struct Kept {
    given: HashMap<(NodeId, Change), u64>,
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

    fn prune(&self, members: &HashMap<NodeId, Change>) {
        self.lock()
            .given
            .retain(|(node, join), _| members.get(node) == Some(join));
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().expect("network name lock")
    }
}

#[derive(Debug, Clone)]
pub(crate) struct NetworkNameHandler {
    network: Arc<NetworkStore>,
    names: Arc<NetworkNameStore>,
    endpoint: Endpoint,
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

            tokio::select! {
                () = tokio::time::sleep(TICK) => (),
                () = self.names.changed.notified() => (),
            }
        }
    }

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

        self.names.take(network, node, join, theirs.clone());
        let generation = self.names.generation();
        if theirs == self.names.held_for(network) {
            self.names.mark_given(node, join, generation);
        }

        Some(())
    }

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
}
