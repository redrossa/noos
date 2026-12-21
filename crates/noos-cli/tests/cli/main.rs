mod accept_runs;
mod autostart;
#[cfg(unix)]
mod comments;
mod common;
mod connect;
mod deps;
mod dispatch;
mod dns;
mod dns_lookups;
#[cfg(target_os = "linux")]
mod dns_setup;
mod duplication;
mod e2e;
mod errors;
mod expose;
#[cfg(target_os = "linux")]
#[path = "../../../noos-node/tests/support/fake_machine.rs"]
#[allow(dead_code)]
mod fake_machine;
mod foreground;
#[cfg(unix)]
mod forward;
mod held_port;
mod help;
mod help_pages;
mod image;
mod install;
mod interop;
mod invite;
mod join;
mod kept_tests;
mod leave;
#[cfg(unix)]
mod leftover;
mod lints;
mod log_lifecycle;
mod name;
mod net;
mod net_name;
mod ninep;
mod node_log;
mod node_process;
#[cfg(unix)]
mod outdated;
#[path = "../../../noos-node/tests/support/peer.rs"]
#[allow(dead_code)]
mod peer;
mod ping;
mod post_quantum;
mod readme;
mod release;
mod remove;
#[cfg(target_os = "linux")]
mod resources;
mod run;
mod run_anywhere;
mod run_here;
#[cfg(unix)]
mod run_tree;
mod services;
mod smoke;
mod start;
mod status;
mod stop;
#[path = "../support/mod.rs"]
#[allow(dead_code)]
mod support;
mod tcp;
mod test_nodes;
mod tree;
mod tree_tcp;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_elevated;
