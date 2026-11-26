//! Peer-to-peer node for Noös.
//!
//! A **node** is the long-running program on each device (a daemon). Nodes talk
//! to each other directly with [iroh]: QUIC connections dialled by node ID, so
//! every hop is encrypted end to end and addressed by key, not by host.
//!
//! This crate is a library only. The `noos` binary (built by `noos-cli`) will
//! start a node with a future `noos daemon` subcommand by calling [`Node::spawn`].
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
//! A node creates its state in [`Config::data_dir`] on first use: its ed25519 secret
//! key (file mode `0600`) and its network record at [`Config::net_path`] — the
//! network ID, each member with the generation its current membership was created
//! at, and markers for members that left. The secret key is never printed or
//! logged; [`iroh::SecretKey`]'s `Debug` is already redacted.
//!
//! [iroh]: https://docs.rs/iroh

mod client;
mod config;
mod error;
mod invite;
mod net;
mod network_id;
mod node;
mod node_id;

pub use client::Client;
pub use config::{Config, NetworkMode};
pub use error::{Error, Result};
pub use invite::Invite;
pub use net::{Member, Network, Pong, Route};
pub use network_id::NetworkId;
pub use node::Node;
pub use node_id::NodeId;
