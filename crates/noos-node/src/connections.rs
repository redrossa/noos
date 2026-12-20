use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, VarInt};

use crate::{NodeId, Route};

const CLOSE_UNUSED: VarInt = VarInt::from_u32(3);

const UNUSED_REASON: &[u8] = b"nothing to say on this connection";

#[derive(Debug)]
struct Held {
    connection: Connection,
    generation: u64,
    route: Option<Route>,
    idle_at: Instant,
}

#[derive(Debug, Default)]
struct Record {
    next_generation: u64,
    held: HashMap<NodeId, Held>,
}

#[derive(Debug, Clone)]
pub(crate) struct Connections {
    idle: Duration,
    record: Arc<Mutex<Record>>,
}

impl Connections {
    pub(crate) fn new(idle: Duration) -> Self {
        Self {
            idle,
            record: Arc::new(Mutex::new(Record::default())),
        }
    }

    pub(crate) fn idle(&self) -> Duration {
        self.idle
    }

    pub(crate) fn hold(&self, node: NodeId, connection: &Connection) {
        let generation = {
            let mut record = self.lock();
            let generation = record.next_generation;
            record.next_generation += 1;
            record.held.insert(
                node,
                Held {
                    connection: connection.clone(),
                    generation,
                    route: route_of(connection),
                    idle_at: Instant::now() + self.idle,
                },
            );
            generation
        };

        self.watch(node, generation, connection.clone());
    }

    pub(crate) fn reuse(&self, node: NodeId) -> Option<Connection> {
        let connection = {
            let record = self.lock();
            record.held.get(&node).map(|held| held.connection.clone())?
        };

        if connection.close_reason().is_some() {
            self.release(node, None);

            return None;
        }

        Some(connection)
    }

    pub(crate) fn used(&self, node: NodeId, connection: &Connection) -> Option<Route> {
        let route = route_of(connection);

        if let Some(held) = self.lock().held.get_mut(&node) {
            held.route = route;
            held.idle_at = Instant::now() + self.idle;
        }

        route
    }

    pub(crate) fn route(&self, node: NodeId) -> Option<Route> {
        self.lock().held.get(&node).and_then(|held| held.route)
    }

    pub(crate) fn forget(&self, node: NodeId) {
        self.hang_up(node, None);
    }

    pub(crate) fn refuse(&self, node: NodeId, code: VarInt, reason: &[u8]) {
        if let Some(held) = self.take(node, None) {
            held.connection.close(code, reason);
        }
    }

    pub(crate) fn forget_all(&self) {
        let held: Vec<Held> = std::mem::take(&mut self.lock().held)
            .into_values()
            .collect();

        for held in held {
            held.connection.close(CLOSE_UNUSED, UNUSED_REASON);
        }
    }

    fn release(&self, node: NodeId, generation: Option<u64>) {
        self.take(node, generation);
    }

    fn hang_up(&self, node: NodeId, generation: Option<u64>) {
        if let Some(held) = self.take(node, generation) {
            held.connection.close(CLOSE_UNUSED, UNUSED_REASON);
        }
    }

    fn take(&self, node: NodeId, generation: Option<u64>) -> Option<Held> {
        let mut record = self.lock();
        let matches = record
            .held
            .get(&node)
            .is_some_and(|held| generation.is_none_or(|wanted| held.generation == wanted));

        if matches {
            record.held.remove(&node)
        } else {
            None
        }
    }

    fn left(&self, node: NodeId, generation: u64) -> Option<Duration> {
        let record = self.lock();
        let held = record.held.get(&node)?;

        if held.generation != generation {
            return None;
        }

        Some(held.idle_at.saturating_duration_since(Instant::now()))
    }

    fn watch(&self, node: NodeId, generation: u64, connection: Connection) {
        let me = self.clone();

        tokio::spawn(async move {
            loop {
                let Some(left) = me.left(node, generation) else {
                    return;
                };

                tokio::select! {
                    _ = connection.closed() => break,
                    () = tokio::time::sleep(left) => {
                        if me
                            .left(node, generation)
                            .is_some_and(|left| !left.is_zero())
                        {
                            continue;
                        }

                        me.hang_up(node, Some(generation));
                        return;
                    },
                }
            }

            me.release(node, Some(generation));
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Record> {
        self.record
            .lock()
            .expect("the connection record is not poisoned")
    }
}

pub(crate) fn route_of(connection: &Connection) -> Option<Route> {
    let paths = connection.paths();

    let path = paths
        .iter()
        .find(iroh::endpoint::Path::is_selected)
        .or_else(|| paths.iter().next())?;

    Some(if path.is_relay() {
        Route::Relayed
    } else {
        Route::Direct
    })
}
