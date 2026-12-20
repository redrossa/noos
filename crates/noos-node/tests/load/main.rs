//! Node tests under load: the steps of a test that once failed by chance on a busy CI runner, in
//! many copies at once on a fixed number of threads, with the test's own assertions and time
//! limits.
//!
//! # The problem
//!
//! Every connection between nodes starts with a post-quantum key exchange, and a node that joins
//! a network sets off about twenty at once, on both sides. Built unoptimized, as `cargo test`
//! built every dependency until it was told otherwise, each costs several times the CPU, so on a
//! busy runner the exchanges of the network's name, which a node gives 4 seconds each, ran out.
//! So `network_name::a_node_that_joins_another_network_takes_its_name` once found the joiner
//! without the name 10 seconds after it joined.
//!
//! # The load
//!
//! Each test here sets up [`COPIES`](under_load::COPIES) copies of a test's steps, a few at a
//! time, and then takes the step that failed in every copy at once, on a runtime of
//! [`THREADS`](under_load::THREADS) threads: the nodes of each copy, all in this process, are the
//! load on the others. That is a fixed load, whatever the machine has, as long as it has
//! [`THREADS`](under_load::THREADS) cores to give. These tests are a test binary of their own, so
//! cargo runs them alone, and their load doesn't slow the other tests.
//!
//! On a Ryzen 5 5600X, with every dependency built unoptimized, a third of the joiners or more
//! were still without the name 10 seconds after joining, and the test failed every time;
//! optimized, as `cargo test` builds them, the slowest learned it in about 3 seconds.
//!
//! # Not on Windows
//!
//! There, the same load is several times heavier for nodes in one process: on an i7-1250U, an
//! optimized build missed the limit at it too. A fixed load that fails whatever the build tells
//! nothing apart, so these run on Linux and macOS.

#[cfg(unix)]
#[path = "../node/common.rs"]
#[allow(dead_code)]
mod common;
// Joining another network, under load.
#[cfg(unix)]
mod under_load;
