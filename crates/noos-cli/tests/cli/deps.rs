//! The dependencies noos is built with, as `cargo deny check` sees them.
//!
//! `cargo deny check` fetches RustSec's advisories, which change without any change to noos,
//! so the tests can't run it. Instead, for each advisory noos was fixed for, they check that
//! `Cargo.lock` resolves the crate to a patched version, and that `deny.toml` doesn't ignore
//! the advisory.

use crate::release::{code_lines, repo_file};

/// A version as `(major, minor, patch)`, so versions compare by their numbers.
fn version(text: &str) -> (u64, u64, u64) {
    let parts: Vec<u64> = text
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.')
        .map(|part| {
            part.parse()
                .unwrap_or_else(|e| panic!("{text:?} is a version: {e}"))
        })
        .collect();
    match parts[..] {
        [major, minor, patch] => (major, minor, patch),
        _ => panic!("{text:?} is a version"),
    }
}

/// Every version of `name` that `Cargo.lock` resolves.
fn locked_versions(name: &str) -> Vec<String> {
    let lock = repo_file("Cargo.lock");
    let lines: Vec<&str> = lock.lines().collect();
    lines
        .windows(2)
        .filter(|pair| pair[0] == format!("name = \"{name}\""))
        .map(|pair| {
            pair[1]
                .strip_prefix("version = \"")
                .and_then(|rest| rest.strip_suffix('"'))
                .unwrap_or_else(|| panic!("{name}'s version follows its name: {:?}", pair[1]))
                .to_owned()
        })
        .collect()
}

/// The version requirement the workspace's `Cargo.toml` pins `name` to.
fn workspace_requirement(name: &str) -> String {
    let manifest = repo_file("Cargo.toml");
    let line = code_lines(&manifest)
        .into_iter()
        .find(|line| line.starts_with(&format!("{name} = ")))
        .unwrap_or_else(|| panic!("Cargo.toml pins {name}"))
        .to_owned();
    let value = line.trim_start_matches(&format!("{name} = "));
    let requirement = match value.strip_prefix('{') {
        Some(table) => table
            .split(',')
            .map(str::trim)
            .find_map(|item| item.strip_prefix("version = "))
            .unwrap_or_else(|| panic!("{line:?} has a version"))
            .to_owned(),
        None => value.to_owned(),
    };
    requirement.trim_matches('"').to_owned()
}

/// RUSTSEC-2026-0649 and RUSTSEC-2026-0650, in serde_json up to 1.0.156.
const SERDE_JSON_ADVISORIES: [&str; 2] = ["RUSTSEC-2026-0649", "RUSTSEC-2026-0650"];
const SERDE_JSON_PATCHED: (u64, u64, u64) = (1, 0, 157);

#[test]
fn serde_json_is_locked_at_a_version_with_both_advisories_patched() {
    let versions = locked_versions("serde_json");
    assert!(!versions.is_empty(), "Cargo.lock has serde_json");
    for locked in versions {
        assert!(
            version(&locked) >= SERDE_JSON_PATCHED,
            "Cargo.lock has serde_json {locked}, which {SERDE_JSON_ADVISORIES:?} affect; \
             they're patched in 1.0.157"
        );
    }
}

#[test]
fn the_workspace_requires_a_serde_json_with_both_advisories_patched() {
    let requirement = workspace_requirement("serde_json");
    assert!(
        version(requirement.trim_start_matches(['^', '='])) >= SERDE_JSON_PATCHED,
        "Cargo.toml lets serde_json resolve to {requirement}, which {SERDE_JSON_ADVISORIES:?} \
         affect; they're patched in 1.0.157"
    );
}

#[test]
fn deny_toml_ignores_neither_serde_json_advisory() {
    let deny = repo_file("deny.toml");
    for line in code_lines(&deny) {
        for id in SERDE_JSON_ADVISORIES {
            assert!(!line.contains(id), "deny.toml ignores {id}: {line:?}");
        }
    }
}
