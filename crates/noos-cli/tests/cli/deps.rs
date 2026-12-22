use crate::release::{code_lines, repo_file};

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

const SERDE_CRATES: [&str; 3] = ["serde", "serde_core", "serde_derive"];
const SERDE_YANKED: [(u64, u64, u64); 1] = [(1, 0, 229)];
const SERDE_UNYANKED: (u64, u64, u64) = (1, 0, 230);

#[test]
fn serde_and_its_crates_are_locked_at_a_version_that_is_not_yanked() {
    assert_deny_toml_denies_yanked_crates_and_ignores_nothing();
    for name in SERDE_CRATES {
        let versions = locked_versions(name);
        assert!(!versions.is_empty(), "Cargo.lock has {name}");
        for locked in versions {
            assert!(
                !SERDE_YANKED.contains(&version(&locked)),
                "Cargo.lock has {name} {locked}, which was yanked from crates.io"
            );
            assert!(
                version(&locked) >= SERDE_UNYANKED,
                "Cargo.lock has {name} {locked}; it needs 1.0.230 or later, after the yanked \
                 1.0.229"
            );
        }
    }
}

#[test]
fn the_workspace_requires_a_serde_after_the_yanked_version() {
    let requirement = workspace_requirement("serde");
    assert!(
        version(requirement.trim_start_matches(['^', '='])) >= SERDE_UNYANKED,
        "Cargo.toml lets serde resolve to {requirement}, which was yanked from crates.io; it \
         needs 1.0.230 or later"
    );
}

fn deny_advisories() -> Vec<String> {
    let deny = repo_file("deny.toml");
    code_lines(&deny)
        .into_iter()
        .skip_while(|line| *line != "[advisories]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .map(str::to_owned)
        .collect()
}

fn assert_deny_toml_denies_yanked_crates_and_ignores_nothing() {
    let advisories = deny_advisories();
    assert!(
        advisories.iter().any(|line| line == "yanked = \"deny\""),
        "deny.toml's [advisories] has `yanked = \"deny\"`: {advisories:?}"
    );
    assert!(
        advisories.iter().any(|line| line == "ignore = []"),
        "deny.toml's [advisories] has `ignore = []`: {advisories:?}"
    );
    let deny = repo_file("deny.toml");
    for line in code_lines(&deny) {
        for name in SERDE_CRATES {
            assert!(
                !line.contains(name),
                "deny.toml names {name}, rather than noos updating it: {line:?}"
            );
        }
    }
}

fn allowed_licenses() -> Vec<String> {
    let deny = repo_file("deny.toml");
    code_lines(&deny)
        .into_iter()
        .skip_while(|line| *line != "[licenses]")
        .skip_while(|line| *line != "allow = [")
        .skip(1)
        .take_while(|line| *line != "]")
        .map(|line| line.trim_end_matches(',').trim_matches('"').to_owned())
        .collect()
}

#[test]
fn deny_toml_allows_crates_licensed_only_under_0bsd() {
    let allowed = allowed_licenses();
    assert!(
        allowed.iter().any(|license| license == "0BSD"),
        "deny.toml's [licenses] allows 0BSD: {allowed:?}"
    );
}

#[test]
fn deny_toml_allows_no_license_that_is_not_permissive() {
    let allowed = allowed_licenses();
    assert!(
        allowed.iter().any(|license| license == "MIT"),
        "{allowed:?}"
    );
    for license in &allowed {
        assert!(
            !["GPL", "LGPL", "AGPL", "MPL", "EPL", "CDDL", "SSPL"]
                .iter()
                .any(|copyleft| license.starts_with(copyleft)),
            "deny.toml's [licenses] allows {license}, which isn't permissive"
        );
    }
}

#[test]
fn deny_toml_says_why_it_allows_0bsd() {
    let deny = repo_file("deny.toml");
    let comments: Vec<&str> = deny
        .lines()
        .skip_while(|line| line.trim() != "[licenses]")
        .take_while(|line| line.trim() != "]")
        .filter(|line| line.trim_start().starts_with('#'))
        .collect();
    assert!(
        comments
            .iter()
            .any(|line| line.contains("0BSD") && line.contains("MIT")),
        "deny.toml's [licenses] says why 0BSD is allowed, next to MIT: {comments:?}"
    );
}
