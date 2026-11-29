//! CLI tests for `noos`.
//!
//! Built as one test binary (with modules) so it compiles once and shares the command
//! table in [`common`].

mod common;
// Local sockets and signals: Unix only for now.
#[cfg(unix)]
mod autostart;
mod dispatch;
mod e2e;
mod errors;
#[cfg(unix)]
mod foreground;
mod help;
#[cfg(unix)]
mod invite;
// `noos join` needs a node to invite from, which is Unix-only for now like the other
// node-running commands.
#[cfg(unix)]
mod join;
// `noos net` and `noos ping` report on a node, and a node needs a Unix socket.
// `noos leave` asks a node, and a node needs a Unix socket.
#[cfg(unix)]
mod leave;
// A leftover file at the socket path of a node that is not running.
#[cfg(unix)]
mod leftover;
#[cfg(unix)]
mod net;
// A node on an older noos, a stand-in on a Unix socket.
#[cfg(unix)]
mod outdated;
#[cfg(unix)]
mod ping;
// `noos resources` reports on a node, and its tests give that node a Linux machine.
#[cfg(target_os = "linux")]
mod resources;
mod smoke;
// `noos start` and `noos stop` run and stop a node, which needs a Unix socket.
#[cfg(unix)]
mod start;
// `noos status` reports a node's lock, which a node takes when it runs.
#[cfg(unix)]
mod status;
#[cfg(unix)]
mod stop;
