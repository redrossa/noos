//! The connections this node holds to its members, which is what its members' links report.
//!
//! A route is only something a live connection can say: nothing else a node has about a member
//! is an address it hopes to reach, not a path traffic went over. So the record of what
//! `noos net` reports as connected has to be the connections themselves, and a connection has to
//! outlive the request that made it — otherwise a `noos net` straight after a `noos ping` that
//! just got an answer reports a member as not connected, which is a fact that stopped being true
//! on the way to the question.
//!
//! Holding every member connection forever is the other failure: a node with a large network
//! would carry connections to members it stopped talking to, and a connection is not free. So a
//! connection is held while something is using it — its window is moved on every use — and hung
//! up once it has gone unused for [`Config::idle_limit`](crate::Config::idle_limit). Hanging up is
//! a normal close, which is what makes the member on the other end drop *its* entry at the same
//! moment: both sides report the same connection or neither does.
//!
//! # What is in the record, and what is not
//!
//! Entries come from the member protocol only, in both directions: this node dialled a member, or
//! a member dialled this node. A join is not in it. The connection a joiner dialled its inviter on
//! carries an offer and an answer and then ends, and what a join leaves behind is two member
//! lists — a member a join has just enrolled is a member with no link until somebody dials it.
//!
//! Membership is the other record, the one on disk ([`NetworkStore`](crate::network_store)). This
//! one is in memory and empty at startup: a restarted node has no connections until the sync it
//! starts with dials its members, and reports only the ones that answered.
//!
//! [`Config::idle_limit`]: crate::Config::idle_limit

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, VarInt};

use crate::{NodeId, Route};

/// Why a node closed a member connection: it is finished with it.
///
/// An application code, like the other reasons in [`remote`](crate::remote), so the member on the
/// other end can tell this apart from a connection that fell over — and closes its own entry for
/// this node as soon as it sees it.
const CLOSE_UNUSED: VarInt = VarInt::from_u32(3);

/// The reason sent with [`CLOSE_UNUSED`].
const UNUSED_REASON: &[u8] = b"nothing to say on this connection";

/// One connection this node holds.
#[derive(Debug)]
struct Held {
    /// The connection itself, which is what a link is reported over and what is hung up when this
    /// entry stops being held.
    connection: Connection,
    /// Which connection this entry stands for.
    ///
    /// A node may dial the same member several times over the life of a network, and the task
    /// watching one of those connections must not be the one to drop the record of the next.
    generation: u64,
    /// Which link this connection's traffic travels on, which is what this node reports for that
    /// member. `None` is a connection with no path to report yet.
    route: Option<Route>,
    /// When this connection stops being worth holding, moved on every use.
    idle_at: Instant,
}

/// The map, plus the generation the next entry gets.
#[derive(Debug, Default)]
struct Record {
    next_generation: u64,
    held: HashMap<NodeId, Held>,
}

/// The connections this node holds to its members.
///
/// Cloned into every task that answers a request or speaks the member protocol: a ping one client
/// asked for has to be visible in the `noos net` another one asks for, and both are answered by
/// their own task.
#[derive(Debug, Clone)]
pub(crate) struct Connections {
    /// How long a connection nobody is using is still held.
    idle: Duration,
    record: Arc<Mutex<Record>>,
}

impl Connections {
    /// A record that holds an unused member connection for `idle`.
    pub(crate) fn new(idle: Duration) -> Self {
        Self {
            idle,
            record: Arc::new(Mutex::new(Record::default())),
        }
    }

    /// How long a connection nobody is using is still held.
    pub(crate) fn idle(&self) -> Duration {
        self.idle
    }

    /// Take `connection` into the record as this node's connection to `node`, and start the task
    /// that drops that entry once the connection ends or goes unused.
    ///
    /// Call this for a member connection in both directions — one this node dialled and one a
    /// member dialled to this node — because what each side reports is what *it* holds, and the two
    /// sides hold the same connection.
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

    /// The connection this node holds for `node`, if it holds one that has not ended.
    ///
    /// Dialling is the expensive and the unreliable half of reaching a member, so a member reached
    /// more than once — a ping now, an announcement later — is dialled once.
    ///
    /// A peer that vanished can stay in the record until something notices, and this is where it
    /// notices: an entry whose connection has ended is dropped here, so the caller dials afresh
    /// rather than sending a ping into a connection that is gone.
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

    /// Note that `node`'s connection was just used: its idle window starts again, and its route is
    /// read off the connection again, because which path a connection uses can change while it
    /// lives.
    ///
    /// This is also the only moment a node can say anything about a member's link: an answer that
    /// arrived on a connection says the connection was there.
    pub(crate) fn used(&self, node: NodeId, connection: &Connection) -> Option<Route> {
        let route = route_of(connection);

        if let Some(held) = self.lock().held.get_mut(&node) {
            held.route = route;
            held.idle_at = Instant::now() + self.idle;
        }

        route
    }

    /// What this node sees for `node` right now: the route of the connection it holds for it, or
    /// `None` when it holds none, which is what a member's link reports.
    pub(crate) fn route(&self, node: NodeId) -> Option<Route> {
        self.lock().held.get(&node).and_then(|held| held.route)
    }

    /// Drop this node's record of `node`, hanging up on the connection it stood for.
    ///
    /// Used when a use of that connection failed: a member that produced no answer on a connection
    /// is not one this node will reach by reusing it, and what this node reports afterwards has to
    /// be a link that is there, not one that once was.
    pub(crate) fn forget(&self, node: NodeId) {
        self.hang_up(node, None);
    }

    /// Drop this node's record of `node`, closing the connection it stood for with `code` and
    /// `reason`: what a node does to a member it no longer takes, so the member's next use of
    /// that connection fails with the reason a stranger gets.
    pub(crate) fn refuse(&self, node: NodeId, code: VarInt, reason: &[u8]) {
        if let Some(held) = self.take(node, None) {
            held.connection.close(code, reason);
        }
    }

    /// Drop every entry, hanging up on each connection: what a node that left its network
    /// does, because none of them is a member's any more.
    pub(crate) fn forget_all(&self) {
        let held: Vec<Held> = std::mem::take(&mut self.lock().held)
            .into_values()
            .collect();

        for held in held {
            held.connection.close(CLOSE_UNUSED, UNUSED_REASON);
        }
    }

    /// Forget an entry without touching its connection, because the connection is over or is not
    /// this node's to end.
    ///
    /// Hanging up on a connection that has already ended would replace the reason that close
    /// carried with this node's own, and a member's "I do not list you" reaches this node only as
    /// that reason.
    ///
    /// With `generation`, only the entry that generation made is dropped: an older connection's
    /// task has nothing to say about a newer one.
    fn release(&self, node: NodeId, generation: Option<u64>) {
        self.take(node, generation);
    }

    /// Forget an entry and hang up on its connection, so the member on the other end stops
    /// reporting a link this node has stopped using.
    fn hang_up(&self, node: NodeId, generation: Option<u64>) {
        if let Some(held) = self.take(node, generation) {
            held.connection.close(CLOSE_UNUSED, UNUSED_REASON);
        }
    }

    /// Take an entry out of the record, if `generation` is the one that made it.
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

    /// How much of `node`'s window is left, if this entry is still what the record holds.
    ///
    /// `None` means the record no longer holds this connection, so the task watching it has
    /// nothing left to do.
    fn left(&self, node: NodeId, generation: u64) -> Option<Duration> {
        let record = self.lock();
        let held = record.held.get(&node)?;

        if held.generation != generation {
            return None;
        }

        Some(held.idle_at.saturating_duration_since(Instant::now()))
    }

    /// Watch one held connection, and drop the record for it when it ends or goes unused.
    ///
    /// One task per connection, because both ways it ends have to be noticed without anybody
    /// polling: `closed()` resolves whenever the connection ends, whoever ended it.
    ///
    /// The idle half is a sleep re-read from the record rather than one long timer: what is left of
    /// the window is looked up again every time the sleep wakes, so a connection that was used
    /// while this task was waiting is held again, and only a connection that is genuinely out of
    /// its window is hung up on.
    fn watch(&self, node: NodeId, generation: u64, connection: Connection) {
        let me = self.clone();

        tokio::spawn(async move {
            loop {
                let Some(left) = me.left(node, generation) else {
                    // Somebody else already stopped holding this connection, or replaced it with a
                    // newer one this task has no say about.
                    return;
                };

                tokio::select! {
                    // The connection ended, however it ended: on the other side, on this one, or
                    // with the endpoint going away. There is nothing left to report a route over,
                    // and nothing to hang up on — and hanging up here would overwrite whatever the
                    // close that ended it said.
                    _ = connection.closed() => break,
                    // The window this task was waiting for. It may have been moved on while this
                    // was waiting, which is what the loop is for: work out what is left now, and
                    // hang up only when nothing is. Hanging up on unused connections is what keeps
                    // a member from accumulating links nobody uses, and a normal close is what
                    // makes that member drop its own entry for this node.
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

/// Which link a connection's traffic travels on.
///
/// iroh keeps one path per address a connection can use and marks one of them as the one carrying
/// application data, which is the only one an answer can have arrived over. A path with a relay
/// server between the two nodes is [`Route::Relayed`]; any other path is [`Route::Direct`].
///
/// `None` is a connection with no path to report, which a connection that has just carried a ping
/// and its answer should not be.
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
