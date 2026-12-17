//! Node tests for `noos-node`.
//!
//! Built as one test binary (with modules) so it compiles once and shares the node
//! helpers in [`common`].
//!
//! [`bounded`]: common::bounded
//! [`TEST_TIMEOUT`]: common::TEST_TIMEOUT
//!
//! Every test gets its own data directory and its own local socket, and nodes use
//! [`noos_node::NetworkMode::LocalOnly`], which has no relays and no address lookup:
//! tests need neither the internet nor n0's servers, and can run in parallel.
//!
//! A test that runs a node wraps its body in [`bounded`], which gives it [`TEST_TIMEOUT`]
//! to finish in. Without that, a node that never answers leaves its test waiting forever:
//! the run stops producing output, and nothing says which test is stuck or why.

mod common;
mod config;
mod connect;
mod connections;
// The DNS query listeners: what ends them when the node stops, and the port they hold.
mod dnsd;
mod ids;
mod invite;
mod join;
// The key exchange connections agree their keys with, and its fallback for a node on 0.1.14.
mod key_exchange;
mod lifecycle;
// A node's name, which it takes from its hostname or its owner, and gives its members.
mod names;
mod network;
// The network's name, which every member shares.
mod network_name;
mod ping;
mod protocols;
mod remove;
// The names a node gives its members, on noos/services/1.
mod services;
// The machines a node reads here have shell scripts for tools, which Windows can't run.
#[cfg(unix)]
mod resources;
// The same: a node's free memory comes from files and a shell-script `vm_stat`.
#[cfg(unix)]
mod usage;
