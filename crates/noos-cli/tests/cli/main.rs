//! CLI tests for `noos`.
//!
//! Built as one test binary (with modules) so it compiles once and shares the command
//! table in [`common`].
//!
//! Every module runs on every platform noos supports, so each command is held to the same
//! output, errors and exit codes on all of them. The exceptions are what only one kind of
//! platform has: Unix signals and socket files ([`leftover`], and the tests in other modules
//! marked `cfg(unix)`), and Windows consoles, firewall rules and accounts ([`windows`]).

// `noos accept-runs`, which members may run commands on a node.
mod accept_runs;
mod autostart;
#[cfg(unix)]
mod comments;
mod common;
// `noos connect`, standard input and output joined to a member's exposed socket, and SSH's proxy
// command through it on Linux and macOS.
mod connect;
// The dependencies' versions, which `cargo deny check` holds to RustSec's advisories and
// to crates.io's yanked versions.
mod deps;
mod dispatch;
// `noos dns`, the network's services each served on a loopback address of its own.
mod dns;
// DNS lookups of the network's services by name, answered while `noos dns` is on.
mod dns_lookups;
// `noos dns setup` and `noos dns remove` where they change nothing of the device: on Linux, where
// they fail before any change. On macOS, Linux and Windows, the changes are the `dns_setup`,
// `dns_setup_linux` and `dns_setup_windows` test binaries'.
#[cfg(target_os = "linux")]
mod dns_setup;
mod e2e;
mod errors;
// `noos expose`, `noos unexpose` and `noos exposed`, and their refusals on Windows.
mod expose;
mod foreground;
// `noos forward`, which serves a Unix socket.
#[cfg(unix)]
mod forward;
mod help;
mod help_pages;
// The container image: its workflows and scripts everywhere, and its containers where
// NOOS_TEST_IMAGE names one.
mod image;
// The installers: install.sh on Linux and macOS, and install.ps1, run on Windows and refusing
// to run elsewhere.
mod install;
mod interop;
mod invite;
mod join;
mod leave;
// The lints clippy holds noos-cli and noos-node to: its pedantic group, but two.
mod lints;
// The lines a node's log has for when it started and why it stopped.
mod log_lifecycle;
// A leftover file at the socket path of a node that is not running. A Windows node is reached
// on a named pipe, which goes away with its node, so there is no file to leave behind.
#[cfg(unix)]
mod leftover;
// `noos name`, and a node's name wherever a command takes a node.
mod name;
mod net;
// `noos net name`, the name every member of a network shares, and the end of `noos net`'s network
// row.
mod net_name;
// A 9P2000.L client, for the tests of the file tree a node serves.
mod ninep;
// A test whose node fails to start shows that node's log.
mod node_log;
// A node on an older noos, a stand-in on a Unix socket.
#[cfg(unix)]
mod outdated;
mod ping;
// The key exchange of the connections between nodes, and its fallback for a node on 0.1.14.
mod post_quantum;
mod remove;
// `noos services`, and `noos forward` by name alone.
mod services;
// The README's introduction, above its Getting started section.
mod readme;
// The release's Windows zip, and the settings of the workflows that build the release.
mod release;
// `noos resources` reports on a node, and its tests give that node a Linux machine.
#[cfg(target_os = "linux")]
mod resources;
// `noos run`, a command run on a member, and the record a node keeps of runs.
mod run;
// `noos run --here`, a command run on a member in a copy of the current folder.
mod run_here;
// `noos run` without a node ID, a command run on whichever node has room for it.
mod run_anywhere;
// Commands run through the 9P file tree's `run/` directories, on Linux and macOS.
#[cfg(unix)]
mod run_tree;
mod smoke;
mod start;
mod status;
mod stop;
// `noos expose` and `noos forward` with TCP addresses, on every platform.
mod tcp;
// The 9P file tree a node serves on Linux and macOS, and doesn't on Windows.
mod tree;
// The same tree on a TCP address, `NOOS_9P_ADDRESS`, on every platform.
mod tree_tcp;
#[cfg(windows)]
mod windows;
// A node started from an elevated shell on Windows, which runs without administrator rights.
#[cfg(windows)]
mod windows_elevated;
