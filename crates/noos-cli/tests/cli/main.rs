//! CLI tests for `noos`.
//!
//! Built as one test binary (with modules) so it compiles once and shares the command
//! table in [`common`].
//!
//! Every module runs on every platform noos supports, so each command is held to the same
//! output, errors and exit codes on all of them. The exceptions are what only one kind of
//! platform has: Unix signals and socket files ([`leftover`], and the tests in other modules
//! marked `cfg(unix)`), and Windows consoles, firewall rules and accounts ([`windows`]).

mod autostart;
mod common;
mod dispatch;
mod e2e;
mod errors;
mod foreground;
mod help;
mod interop;
mod invite;
mod join;
mod leave;
// A leftover file at the socket path of a node that is not running. A Windows node is reached
// on a named pipe, which goes away with its node, so there is no file to leave behind.
#[cfg(unix)]
mod leftover;
mod net;
mod ping;
mod smoke;
mod start;
mod status;
mod stop;
#[cfg(windows)]
mod windows;
