//! The build the tests run on: `cargo test` builds every dependency optimized, and noos's own
//! crates as it always has.
//!
//! Every connection between nodes starts with a post-quantum key exchange, and each of a node's
//! protocols dials a connection of its own, so a node that joins a network sets off about twenty
//! of them at once, on both sides. Built without optimization, as `cargo test` builds everything
//! unless told otherwise, the key exchange, rustls, iroh and tokio cost many times the CPU they
//! do optimized, and a busy runner then spends seconds on each connection. That is longer than
//! the 4 seconds a node gives one exchange of the network's name, so
//! `network_name::a_node_that_joins_another_network_takes_its_name` once found the joiner without
//! the name 10 seconds after it joined; and it is how the connection a `noos run` dials, which a
//! node gives 5 seconds, could run out, as when `accept_runs::no_member_may_run_commands_until_one_is_added`
//! exited 255 once. On a machine kept that busy, a joiner built this way learned the name in
//! about 2 seconds, rather than in 3 to 18 unoptimized.

use crate::release::{code_lines, repo_file};

/// The table that sets how `cargo test`, and any build with the dev profile, builds the
/// dependencies: every package that isn't one of the workspace's.
const DEPENDENCIES: &str = "[profile.dev.package.\"*\"]";

/// The settings the workspace's `Cargo.toml` gives in the table `header`, as `(key, value)`,
/// each without the comment after it: `None` when it has no such table.
fn table(header: &str) -> Option<Vec<(String, String)>> {
    let manifest = repo_file("Cargo.toml");
    let lines: Vec<&str> = code_lines(&manifest)
        .into_iter()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .collect();
    let start = lines.iter().position(|line| *line == header)?;
    let settings = lines[start + 1..]
        .iter()
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect();
    Some(settings)
}

/// The dev profile builds every dependency with `opt-level` 2 or 3, and the test profile, which
/// takes its settings from the dev profile, sets nothing of its own, so `cargo test` builds that
/// way too.
#[test]
fn the_tests_build_every_dependency_optimized() {
    let settings =
        table(DEPENDENCIES).unwrap_or_else(|| panic!("Cargo.toml has a {DEPENDENCIES} table"));
    let level = settings
        .iter()
        .find(|(key, _)| key == "opt-level")
        .map(|(_, value)| value.as_str())
        .unwrap_or_else(|| panic!("{DEPENDENCIES} sets opt-level: {settings:?}"));
    assert!(
        matches!(level, "2" | "3"),
        "{DEPENDENCIES} sets opt-level to 2 or 3, not {level}"
    );

    let manifest = repo_file("Cargo.toml");
    let own: Vec<&str> = code_lines(&manifest)
        .into_iter()
        .filter(|line| line.starts_with("[profile.test"))
        .collect();
    assert!(own.is_empty(), "Cargo.toml sets the test profile: {own:?}");
}
