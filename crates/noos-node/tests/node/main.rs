mod common;
mod config;
mod connect;
mod connections;
mod dns_interface;
mod dnsd;
#[cfg(unix)]
#[path = "../support/fake_machine.rs"]
#[allow(dead_code)]
mod fake_machine;
mod ids;
mod invite;
mod join;
mod key_exchange;
mod kinds;
mod lifecycle;
mod lo0_aliases;
#[cfg(unix)]
mod machine;
mod names;
mod network;
mod network_name;
#[path = "../support/peer.rs"]
mod peer;
mod ping;
mod protocols;
mod remove;
#[cfg(unix)]
mod resources;
mod services;
mod setup_ports;
#[cfg(unix)]
mod usage;
