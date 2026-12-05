//! The dependency check: `cargo deny check`, one of CONTRIBUTING.md's checks.
//!
//! cargo-deny reads its settings from `deny.toml` at the repo root and checks every crate in
//! the dependency tree for RustSec advisories (`advisories`), licenses (`licenses`), sources
//! (`sources`) and banned or duplicate crates (`bans`). `scripts/checks.sh` runs it, so the
//! gate container and CI's `Lint and test` job do too, and `.github/workflows/advisories.yml`
//! checks `main` for new advisories daily.
//!
//! The test jobs on each platform have only Rust, not cargo-deny, and advisories come from a
//! database online, so these tests check the settings cargo-deny runs with. Each test names
//! the cargo-deny behavior a setting gives: see
//! <https://embarkstudios.github.io/cargo-deny/checks/cfg.html>.

use crate::image::job;
use crate::release::{code_lines, repo_file};

/// The check, as CONTRIBUTING.md and `scripts/checks.sh` list it.
const CHECK: &str = "cargo deny check";

/// The licenses a crate may have, from the issue. A crate offering a choice needs only one.
const LICENSES: &[&str] = &[
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-1-Clause",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "ISC",
    "MIT",
    "MIT-0",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
];

/// crates.io's registry, as `Cargo.lock` names it.
const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// A TOML file's table `[name]`: its `key = value` settings in order, with comments removed
/// and an array spread over several lines joined onto one.
fn table(text: &str, name: &str) -> Vec<(String, String)> {
    let header = format!("[{name}]");
    let lines = code_lines(text);
    let start = lines
        .iter()
        .position(|line| *line == header)
        .unwrap_or_else(|| panic!("`{header}` is set"));
    let mut settings = Vec::new();
    let mut rest = lines[start + 1..]
        .iter()
        .take_while(|line| !line.starts_with('['));
    while let Some(line) = rest.next() {
        let (key, value) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("`{line}` in `{header}` is `key = value`"));
        let mut value = value.trim().to_owned();
        if value == "[" {
            for item in rest.by_ref() {
                if *item == "]" {
                    break;
                }
                value.push_str(item);
            }
            value.push(']');
        }
        settings.push((key.trim().to_owned(), value));
    }
    settings
}

/// The value `[name]` sets `key` to, if it sets it.
fn setting(text: &str, name: &str, key: &str) -> Option<String> {
    table(text, name)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, value)| value)
}

/// The strings in an array value such as `["a", "b",]`.
fn strings(array: &str) -> Vec<String> {
    let inner = array
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_else(|| panic!("`{array}` is an array"));
    inner
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| item.trim_matches('"').to_owned())
        .collect()
}

/// The tables in an array value such as `[{ id = "a", reason = "b" },]`, each as its text
/// between the braces. Panics on anything else in the array, such as a bare string.
fn inline_tables(array: &str) -> Vec<String> {
    let mut inner = array
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_else(|| panic!("`{array}` is an array"))
        .trim();
    let mut tables = Vec::new();
    while !inner.is_empty() {
        let rest = inner
            .strip_prefix('{')
            .unwrap_or_else(|| panic!("`{inner}` starts with a table"));
        let end = rest
            .find('}')
            .unwrap_or_else(|| panic!("`{inner}` closes its table"));
        tables.push(rest[..end].trim().to_owned());
        inner = rest[end + 1..].trim_start().trim_start_matches(',').trim();
    }
    tables
}

/// Why `ignore`, the advisories cargo-deny ignores, would let more through than an advisory
/// named by its ID with the reason beside it, or `None` if it doesn't.
///
/// cargo-deny also takes a crate in `ignore`, as `"name@version"` or `{ crate = ... }`, which
/// ignores every advisory and yank of that crate, and takes an ID with no reason.
fn ignore_problem(ignore: &str) -> Option<String> {
    if !ignore.starts_with('[') || !ignore.ends_with(']') {
        return Some(format!("`{ignore}` is not an array"));
    }
    let inner = ignore[1..ignore.len() - 1].trim();
    if !inner.is_empty() && !inner.starts_with('{') {
        return Some(format!("`{inner}` is not `{{ id = ..., reason = ... }}`"));
    }
    for entry in inline_tables(ignore) {
        // Exactly `id = "<ID>", reason = "<reason>"`: a reason may hold commas and `=`.
        let fields = entry
            .strip_prefix("id = \"")
            .and_then(|rest| rest.split_once('"'));
        let Some((id, rest)) = fields else {
            return Some(format!("`{entry}` doesn't start with `id = \"<ID>\"`"));
        };
        let parts: Vec<&str> = id.split('-').collect();
        let id_ok = parts.len() == 3
            && parts[0] == "RUSTSEC"
            && parts[1].len() == 4
            && parts[2].len() == 4
            && parts[1..]
                .iter()
                .all(|part| part.bytes().all(|b| b.is_ascii_digit()));
        if !id_ok {
            return Some(format!("`{id}` in `{entry}` is not a RustSec ID"));
        }
        let reason = rest
            .strip_prefix(", reason = \"")
            .and_then(|rest| rest.strip_suffix('"'));
        if reason.is_none_or(|reason| reason.trim().is_empty()) {
            return Some(format!("`{entry}` gives no reason, or more than one"));
        }
    }
    None
}

/// The versions of a crate in `Cargo.lock`, with each one's source, or `None` for a path.
fn locked(lock: &str, name: &str) -> Vec<(String, Option<String>)> {
    packages(lock)
        .into_iter()
        .filter(|(n, _, _)| n == name)
        .map(|(_, version, source)| (version, source))
        .collect()
}

/// Every package in `Cargo.lock`: its name, version and source, or `None` for a path.
fn packages(lock: &str) -> Vec<(String, String, Option<String>)> {
    lock.split("[[package]]")
        .skip(1)
        .map(|package| {
            let field = |key: &str| {
                package.lines().find_map(|line| {
                    line.strip_prefix(&format!("{key} = "))
                        .map(|value| value.trim_matches('"').to_owned())
                })
            };
            (
                field("name").expect("a package has a name"),
                field("version").expect("a package has a version"),
                field("source"),
            )
        })
        .collect()
}

/// A version's numbers, `1.2.3` as `[1, 2, 3]`, ignoring any `-pre` or `+build`.
fn numbers(version: &str) -> Vec<u64> {
    version
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.')
        .map(|n| n.parse().unwrap_or_else(|e| panic!("`{version}`: {e}")))
        .collect()
}

#[test]
fn dependencies_check_is_one_of_the_checks() {
    let checks = repo_file("scripts/checks.sh");
    assert!(
        checks.lines().any(|line| line == CHECK),
        "scripts/checks.sh runs `{CHECK}`"
    );

    // scripts/test-checks.sh also keeps checks.sh's list and this one the same.
    let contributing = repo_file("CONTRIBUTING.md");
    let section = contributing
        .split("\n## Checks\n")
        .nth(1)
        .expect("CONTRIBUTING.md has a Checks section");
    let list = section
        .split("```sh\n")
        .nth(1)
        .and_then(|rest| rest.split("\n```").next())
        .expect("the Checks section lists the checks");
    assert!(
        list.lines()
            .any(|line| line.split('#').next().unwrap().trim() == CHECK),
        "CONTRIBUTING.md's Checks list shows `{CHECK}`"
    );
}

#[test]
fn dependencies_check_runs_the_pinned_cargo_deny_everywhere_the_checks_run() {
    let mise = repo_file("mise.toml");
    let pinned = code_lines(&mise)
        .into_iter()
        .find_map(|line| line.strip_prefix("cargo-deny = "))
        .expect("mise.toml pins cargo-deny");
    let version = pinned.trim_matches('"');
    assert_eq!(
        numbers(version).len(),
        3,
        "cargo-deny is pinned to an exact version, not `{version}`"
    );

    // The gate container installs it with the other tools the checks need.
    let gate = repo_file("docker/gate.Dockerfile");
    let install = code_lines(&gate)
        .into_iter()
        .find(|line| line.starts_with("RUN mise install"))
        .expect("the gate container installs the checks' tools");
    assert!(
        install.split_whitespace().any(|tool| tool == "cargo-deny"),
        "the gate container installs cargo-deny: `{install}`"
    );
    assert!(
        !code_lines(&gate)
            .iter()
            .any(|line| line.starts_with("MISE_DISABLE_TOOLS=") && line.contains("cargo-deny")),
        "the gate container doesn't disable cargo-deny"
    );

    // CI's Lint and test job runs checks.sh with every tool mise.toml pins.
    let ci = job(&repo_file(".github/workflows/ci.yml"), "check");
    let lines = code_lines(&ci);
    for line in [
        "name: Lint and test",
        "- uses: jdx/mise-action@v5",
        "run: sh scripts/checks.sh",
    ] {
        assert!(lines.contains(&line), "CI's Lint and test job has `{line}`");
    }
    assert!(
        !ci.contains("install_args"),
        "CI's Lint and test job installs every pinned tool, cargo-deny included"
    );
}

#[test]
fn dependencies_check_covers_every_target_feature_and_dev_dependency() {
    let deny = repo_file("deny.toml");
    assert_eq!(
        setting(&deny, "graph", "all-features").as_deref(),
        Some("true"),
        "every feature of every workspace crate is on"
    );
    // With no `targets`, cargo-deny keeps the dependencies of every target, and without
    // `exclude-dev` it keeps dev dependencies.
    for key in [
        "targets",
        "exclude",
        "exclude-dev",
        "exclude-unpublished",
        "no-default-features",
        "features",
    ] {
        assert_eq!(
            setting(&deny, "graph", key),
            None,
            "`[graph]` doesn't set `{key}`, which would leave crates out"
        );
    }
}

#[test]
fn dependencies_check_fails_on_vulnerable_unsound_and_yanked_crates() {
    let deny = repo_file("deny.toml");
    // Vulnerabilities always fail in cargo-deny's config version 2, the only one it takes.
    for key in ["version", "vulnerability", "severity-threshold", "notice"] {
        assert_eq!(
            setting(&deny, "advisories", key),
            None,
            "`[advisories]` doesn't set `{key}`, from the old config that let vulnerabilities pass"
        );
    }
    // Unsound code fails for every crate unless `unsound` says otherwise.
    let unsound = setting(&deny, "advisories", "unsound");
    assert!(
        unsound.is_none() || unsound.as_deref() == Some("\"all\""),
        "unsound code fails for every crate, not only `{unsound:?}`"
    );
    assert_eq!(
        setting(&deny, "advisories", "yanked").as_deref(),
        Some("\"deny\""),
        "a yanked version fails"
    );
}

#[test]
fn dependencies_check_fails_on_unmaintained_direct_dependencies_only() {
    let deny = repo_file("deny.toml");
    // `workspace`: only crates a workspace crate depends on directly.
    assert_eq!(
        setting(&deny, "advisories", "unmaintained").as_deref(),
        Some("\"workspace\""),
        "an unmaintained crate fails only when noos depends on it directly"
    );
}

#[test]
fn dependencies_check_ignores_an_advisory_only_by_its_id_with_a_reason() {
    let deny = repo_file("deny.toml");
    let ignore = setting(&deny, "advisories", "ignore").unwrap_or_else(|| "[]".to_owned());
    assert_eq!(ignore_problem(&ignore), None, "deny.toml's `ignore`");

    // The rule itself, so an empty list above proves something.
    assert_eq!(ignore_problem("[]"), None);
    assert_eq!(
        ignore_problem(
            r#"[{ id = "RUSTSEC-2026-0620", reason = "Only AVX-512, which noos doesn't build" },]"#
        ),
        None
    );
    for wrong in [
        r#"["RUSTSEC-2026-0620"]"#,
        r#"["curve25519-dalek@5.0.0"]"#,
        r#"[{ crate = "curve25519-dalek@5.0.0", reason = "Not affected" }]"#,
        r#"[{ id = "RUSTSEC-2026-0620" }]"#,
        r#"[{ id = "RUSTSEC-2026-0620", reason = "" }]"#,
        r#"[{ id = "GHSA-xxxx-xxxx-xxxx", reason = "Not affected" }]"#,
    ] {
        assert!(ignore_problem(wrong).is_some(), "`{wrong}` is refused");
    }
}

#[test]
fn dependencies_check_allows_only_the_listed_licenses() {
    let deny = repo_file("deny.toml");
    let allow = setting(&deny, "licenses", "allow").expect("`[licenses]` sets `allow`");
    assert_eq!(strings(&allow), LICENSES, "the allowed licenses");
    // A crate offering a choice, `A OR B`, passes when one is allowed: cargo-deny's own rule.
    // Nothing else lets a license through.
    for key in ["exceptions", "clarify", "private", "unused-allowed-license"] {
        assert_eq!(
            setting(&deny, "licenses", key),
            None,
            "`[licenses]` doesn't set `{key}`"
        );
    }
    for table in [
        "[[licenses.exceptions]]",
        "[[licenses.clarify]]",
        "[licenses.private]",
    ] {
        assert!(
            !code_lines(&deny).contains(&table),
            "deny.toml has no `{table}`"
        );
    }
}

#[test]
fn dependencies_check_allows_only_crates_io_and_paths() {
    let deny = repo_file("deny.toml");
    for key in ["unknown-registry", "unknown-git"] {
        assert_eq!(
            setting(&deny, "sources", key).as_deref(),
            Some("\"deny\""),
            "`{key}` fails"
        );
    }
    // Without `allow-registry`, crates.io is the only registry allowed.
    for key in ["allow-registry", "allow-git", "allow-org", "private"] {
        assert_eq!(
            setting(&deny, "sources", key),
            None,
            "`[sources]` doesn't set `{key}`"
        );
    }

    // Every crate is from crates.io, or a path: the noos crates and the vendored netwatch.
    let lock = repo_file("Cargo.lock");
    for (name, version, source) in packages(&lock) {
        if let Some(source) = source {
            assert_eq!(source, CRATES_IO, "{name} {version} is from crates.io");
        }
    }
    assert_eq!(
        locked(&lock, "netwatch")
            .into_iter()
            .map(|(_, source)| source)
            .collect::<Vec<_>>(),
        [None],
        "netwatch is the vendored one"
    );
}

#[test]
fn dependencies_check_allows_several_versions_of_a_crate() {
    let deny = repo_file("deny.toml");
    assert_eq!(
        setting(&deny, "bans", "multiple-versions").as_deref(),
        Some("\"allow\""),
        "several versions of a crate pass"
    );
    for key in ["deny", "skip", "skip-tree"] {
        let value = setting(&deny, "bans", key);
        assert!(
            value.is_none() || value.as_deref() == Some("[]"),
            "`[bans]` bans no crate with `{key}`"
        );
    }
}

#[test]
fn dependencies_are_updated_past_their_advisories_and_yanks() {
    let lock = repo_file("Cargo.lock");
    // RUSTSEC-2026-0620, fixed in curve25519-dalek 5.1.0.
    for (version, _) in locked(&lock, "curve25519-dalek") {
        assert!(
            numbers(&version) >= vec![5, 1, 0],
            "curve25519-dalek {version} is 5.1.0 or later"
        );
    }
    // The versions crates.io yanked.
    for (name, yanked) in [("sha2", "0.11.2"), ("pin-project-lite", "0.2.18")] {
        let versions = locked(&lock, name);
        assert!(!versions.is_empty(), "{name} is in Cargo.lock");
        for (version, _) in versions {
            assert_ne!(version, yanked, "{name} {yanked} is yanked");
        }
    }
}

#[test]
fn dependencies_advisories_are_checked_on_main_daily() {
    let workflow = repo_file(".github/workflows/advisories.yml");
    let lines = code_lines(&workflow);
    // A scheduled run checks out the default branch, main, and GitHub notifies the
    // maintainer when it fails.
    assert!(
        lines.contains(&"schedule:"),
        "advisories.yml runs on a schedule"
    );
    let cron = lines
        .iter()
        .find_map(|line| line.strip_prefix("- cron: "))
        .expect("advisories.yml has a cron schedule")
        .trim_matches('"');
    let fields: Vec<&str> = cron.split_whitespace().collect();
    assert_eq!(fields.len(), 5, "`{cron}` is a cron schedule");
    assert!(
        fields[..2]
            .iter()
            .all(|field| field.bytes().all(|b| b.is_ascii_digit())),
        "`{cron}` runs at one minute of one hour"
    );
    assert_eq!(fields[2..], ["*", "*", "*"], "`{cron}` runs every day");
    assert!(
        !workflow.contains("ref:"),
        "advisories.yml checks out main, the default branch"
    );

    for line in [
        "- uses: actions/checkout@v7",
        "- uses: jdx/mise-action@v5",
        "run: cargo deny check advisories",
    ] {
        assert!(lines.contains(&line), "advisories.yml has `{line}`");
    }
    let install = lines
        .iter()
        .find_map(|line| line.strip_prefix("install_args: "));
    assert!(
        install.is_none_or(|tools| tools.split_whitespace().any(|tool| tool == "cargo-deny")),
        "advisories.yml installs the pinned cargo-deny"
    );
}
