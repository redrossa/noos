//! CLI tests for `noos`.
//!
//! Built as one test binary (with modules) so it compiles once and shares the command
//! table in [`common`].

mod common;
// Local sockets and signals: Unix only for now.
#[cfg(unix)]
mod autostart;
#[cfg(unix)]
mod daemon;
mod dispatch;
mod e2e;
mod errors;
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
#[cfg(unix)]
mod net;
#[cfg(unix)]
mod ping;
mod smoke;
