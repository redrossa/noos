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
mod smoke;
