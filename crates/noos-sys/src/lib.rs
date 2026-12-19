//! The calls Noös makes to the operating system that std, tokio and its other dependencies
//! don't wrap safely, each behind a safe function.
//!
//! This is the one noos crate allowed `unsafe` code: every other forbids it. Each `unsafe`
//! block says why it's sound in a `// SAFETY:` comment, and each function has a test on the
//! platform it exists on. Only the maintainer changes this crate (see AGENTS.md): a change that
//! needs a new call stops and says so.

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(windows)]
pub mod windows;

#[cfg(windows)]
pub mod basic_user;

#[cfg(all(windows, feature = "testing"))]
pub mod testing;
