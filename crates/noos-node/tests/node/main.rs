//! Node tests for `noos-node`.
//!
//! Built as one test binary (with modules) so it compiles once and shares the node
//! helpers in [`common`].
//!
//! Every test gets its own data directory and its own local socket, and nodes use
//! [`noos_node::NetworkMode::LocalOnly`], which has no relays and no address lookup:
//! tests need neither the internet nor n0's servers, and can run in parallel.

mod common;
mod config;
mod connect;
mod ids;
mod lifecycle;
mod network;
mod ping;
