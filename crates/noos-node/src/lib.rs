//! Peer-to-peer node for Noös.
//!
//! A **node** is the long-running program on each device (a daemon). Nodes talk
//! to each other directly with [iroh]: QUIC connections dialled by node ID, so
//! every hop is encrypted end to end and addressed by key, not by host.
//!
//! This crate is a library only. The `noos` binary (built by `noos-cli`) runs a node
//! in the foreground with `noos daemon` by calling [`Node::spawn`], and starts the
//! same command in the background when a command needs a node that is not running.
//!
//! # Who talks to whom
//!
//! The CLI never talks to a remote node. It talks to *its* local node over a
//! Unix domain socket, and the local node talks to the other nodes:
//!
//! ```text
//! node A                                                        node B
//!
//! noos ping B
//!   |  Client::ping (local socket)
//!   v
//! Node A  -------------------- iroh: ping --------------------> Node B
//! Node A  <-------------------- iroh: pong -------------------- Node B
//!   |  Pong
//!   v
//! prints the round-trip time
//! ```
//!
//! [`Client`] is the CLI half of that line, [`Node`] the daemon half.
//!
//! # One node per data directory
//!
//! Two commands started at the same moment would otherwise both decide no node is
//! running and start two daemons sharing one secret key and one socket. So a node
//! first takes an exclusive lock on `<data_dir>/node.lock`, and a second node in the
//! same directory fails with [`Error::AlreadyRunning`] instead.
//!
//! The lock is held by an open file, so a node that is killed leaves no lock behind.
//! A [`Config::socket_path`] that exists while the lock is free is therefore a
//! leftover file: the node that takes the lock deletes it and binds its own.
//!
//! [`Node::spawn`] binds the socket last, after the lock, the key and the endpoint,
//! so "the socket answers" is a reliable readiness signal for anything starting a
//! node in the background. [`Client::connect`] is how it asks.
//!
//! # Trust: one network, not a web of pairs
//!
//! A node is in **at most one network**, and trust belongs to that network rather
//! than to the pair of nodes that happened to meet. Everyone in it may reach
//! everyone else, and any member may invite a new one.
//!
//! Pairwise membership is what this design replaces. If A invites B and then C:
//!
//! ```text
//!   trust per pair              membership of the network
//!   A: {B, C}                   A: {B, C}
//!   B: {A}          ---->       B: {A, C}
//!   C: {A}                      C: {A, B}
//! ```
//!
//! With the left-hand lists, C pinging B fails because neither lists the other.
//! A **network** is a random [`NetworkId`] plus one member set that every member
//! holds a copy of, so the right-hand lists are what members actually store.
//!
//! A node in no network has [`Network::network`] == `None`. Inviting and being
//! accepted is what forms one.
//!
//! # Joining and inviting
//!
//! - `noos invite` on any member makes an [`Invite`]: the inviter's address plus a
//!   one-time secret. It deliberately carries no network ID, so a node that is in no
//!   network can be invited and start one.
//! - `noos join <invite>` dials the inviter and presents the secret. The inviter
//!   checks it, returns its network ID and full member list, and announces the new
//!   member to every member it can reach.
//! - A member accepts an announcement without seeing a secret of its own: iroh
//!   authenticates the sender by key, and what makes the announcement valid is that
//!   the sender is already a member.
//!
//! # Keeping the member lists the same everywhere
//!
//! Whenever two members connect, they exchange their member lists for their shared
//! network ID and merge them. Lists for different network IDs are never merged, so
//! a node can never be pulled into a stranger's network. A member that was offline
//! during a join learns about it from the next member it reaches:
//!
//! ```text
//! A, B members          B offline while A invites C, and C joins
//!
//! A: {B, C}   B: {A}    <- B missed it
//! B restarts and dials A
//! they merge  ->  A: {B, C}   B: {A, C}
//! ```
//!
//! A member record holds more than an ID: it holds the addresses that member was
//! last reachable on, because two members must be able to dial each other without a
//! lookup service, which is exactly the situation in [`NetworkMode::LocalOnly`].
//!
//! # Connections are dialled when needed
//!
//! Membership says who this node will talk to; it does not keep a link open to all
//! of them. A ping, a join, or a sync dials the member it needs. [`Network::members`]
//! lists every member, and a [`Member`] whose `connection` is `None` is trusted but
//! not connected right now.
//!
//! # Leaving
//!
//! `noos leave` announces the departure to every member this node can reach, then
//! forgets the network. The node keeps its secret key, so its [`NodeId`] is
//! unchanged and it can be invited again later.
//!
//! A removal is recorded as a marker rather than deleted, otherwise an offline
//! member's older copy of the list would re-add the node at the next sync:
//!
//! ```text
//! A, B, C members       B offline while C leaves
//!
//! A: {B, C removed}     B: {A, C}      <- B's copy still holds C
//! B restarts and syncs with A
//! C stays removed on both
//! ```
//!
//! A later join must win over an older removal marker, so membership is tracked per
//! join rather than per node ID: each join is a new generation of that member, and
//! the record with the newer generation is the one that counts.
//!
//! # State
//!
//! A node keeps its state in [`Config::data_dir`], which [`Node::spawn`] creates with
//! mode `0700`: its ed25519 secret key at [`Config::secret_key_path`] (mode `0600`, so
//! only its owner can read it), the lock that says which node owns the directory, and
//! [`Config::log_path`], where a node started in the background writes its output. The
//! secret key is never printed or logged; [`iroh::SecretKey`]'s `Debug` is already
//! redacted.
//!
//! A node writes [`Config::network_path`] only once it has a network, so the file's
//! absence means the node is in no network rather than a network with no members.
//!
//! [iroh]: https://docs.rs/iroh

mod client;
mod config;
mod error;
mod invite;
mod lock;
mod network;
mod network_id;
mod node;
mod node_id;
mod protocol;

pub use client::Client;
pub use config::{Config, ENV_HOME, ENV_NETWORK, NETWORK_LOCAL, NetworkMode};
pub use error::{Error, Result};
pub use invite::Invite;
pub use network::{Member, Network, Pong, Route};
pub use network_id::NetworkId;
pub use node::Node;
pub use node_id::NodeId;
