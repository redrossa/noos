//! The lints `cargo clippy --all-targets --locked -- -D warnings` holds `noos-cli` and
//! `noos-node` to: clippy's `pedantic` group, all but `missing_errors_doc` and
//! `missing_panics_doc`, set once in the workspace's `Cargo.toml`. `noos-sys` keeps its own.
//!
//! The checks in docs/checks.md run that command on Linux, and CI's `Clippy (macos)` and
//! `Clippy (windows)` jobs on the other platforms, so these tests don't lint the whole
//! workspace again. They check what the command depends on instead:
//!
//! - the workspace's lint settings, and that the two crates take them and nothing else;
//! - that clippy, run with those settings on a small crate of its own, fails on a pedantic
//!   lint in its sources and in its tests, and not on the two lints left out;
//! - that no source in the two crates turns a clippy lint off, and no clippy configuration
//!   file loosens one, such as a higher `too_many_lines` threshold.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use tempfile::TempDir;

use crate::release::{code_lines, repo, repo_file};

/// The crates held to the workspace's lints.
const LINTED_CRATES: [&str; 2] = ["noos-cli", "noos-node"];

/// The pedantic lints left out: functions needn't document their errors and panics.
const LEFT_OUT: [&str; 2] = ["missing_errors_doc", "missing_panics_doc"];

/// The lines of the table `header` names in a TOML file, without comments or blank lines,
/// or `None` if the file has no such table.
fn table<'a>(text: &'a str, header: &str) -> Option<Vec<&'a str>> {
    let lines = code_lines(text);
    let start = lines.iter().position(|line| *line == header)?;
    Some(
        lines[start + 1..]
            .iter()
            .take_while(|line| !line.starts_with('['))
            .copied()
            .collect(),
    )
}

/// The `key = value` pairs of a table's lines, both trimmed.
fn pairs<'a>(lines: &[&'a str]) -> Vec<(&'a str, &'a str)> {
    lines
        .iter()
        .map(|line| {
            let (key, value) = line
                .split_once('=')
                .unwrap_or_else(|| panic!("{line:?} is `key = value`"));
            (key.trim(), value.trim())
        })
        .collect()
}

/// The headers of every table in a TOML file whose name starts with `prefix`.
fn headers_starting_with<'a>(text: &'a str, prefix: &str) -> Vec<&'a str> {
    code_lines(text)
        .into_iter()
        .filter(|line| line.starts_with(prefix))
        .collect()
}

#[test]
fn the_workspace_turns_on_pedantic_lints_for_noos_cli_and_noos_node_but_not_noos_sys() {
    let manifest = repo_file("Cargo.toml");

    let clippy = table(&manifest, "[workspace.lints.clippy]")
        .expect("Cargo.toml has a [workspace.lints.clippy] table");
    let clippy = pairs(&clippy);
    let mut keys: Vec<&str> = clippy.iter().map(|(key, _)| *key).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["missing_errors_doc", "missing_panics_doc", "pedantic"],
        "[workspace.lints.clippy] sets the pedantic group and leaves out exactly {LEFT_OUT:?}"
    );
    for (key, value) in &clippy {
        let allowed = *value == "\"allow\"" || value.contains("level = \"allow\"");
        if LEFT_OUT.contains(key) {
            assert!(allowed, "{key} is allowed, not {value}");
        } else {
            assert!(
                value.contains("\"warn\"") || value.contains("\"deny\""),
                "pedantic warns or is denied, not {value}"
            );
        }
    }

    let rust = table(&manifest, "[workspace.lints.rust]")
        .expect("Cargo.toml still has a [workspace.lints.rust] table");
    assert_eq!(
        pairs(&rust),
        [("unsafe_code", "\"forbid\"")],
        "[workspace.lints.rust] still forbids unsafe code, and only that"
    );

    for name in LINTED_CRATES {
        let crate_manifest = repo_file(&format!("crates/{name}/Cargo.toml"));
        assert_eq!(
            table(&crate_manifest, "[lints]"),
            Some(vec!["workspace = true"]),
            "{name} takes the workspace's lints"
        );
        assert_eq!(
            headers_starting_with(&crate_manifest, "[lints."),
            Vec::<&str>::new(),
            "{name} adds no lints of its own to the workspace's"
        );
    }

    let sys = repo_file("crates/noos-sys/Cargo.toml");
    assert_eq!(
        table(&sys, "[lints]"),
        None,
        "noos-sys doesn't take the workspace's lints"
    );
    assert_eq!(
        headers_starting_with(&sys, "[lints"),
        ["[lints.rust]", "[lints.clippy]"],
        "noos-sys keeps its own lint tables"
    );
    assert_eq!(
        table(&sys, "[lints.rust]").map(|lines| pairs(&lines)),
        Some(vec![("unsafe_op_in_unsafe_fn", "\"deny\"")]),
        "noos-sys's rust lints are unchanged"
    );
    assert_eq!(
        table(&sys, "[lints.clippy]").map(|lines| pairs(&lines)),
        Some(vec![
            ("undocumented_unsafe_blocks", "\"deny\""),
            ("pedantic", "{ level = \"warn\", priority = -1 }"),
            ("missing_errors_doc", "\"allow\""),
            ("missing_panics_doc", "\"allow\""),
        ]),
        "noos-sys's clippy lints are unchanged"
    );

    // Clippy reads a `clippy.toml` or `.clippy.toml` from a crate's folder or any folder
    // above it, which could raise thresholds such as `too_many_lines`'s 100 lines.
    let mut folders = vec![repo()];
    folders.extend(LINTED_CRATES.map(|name| repo().join("crates").join(name)));
    folders.push(repo().join("crates"));
    for folder in folders {
        for file in ["clippy.toml", ".clippy.toml"] {
            let path = folder.join(file);
            assert!(
                !path.exists(),
                "{} configures clippy; noos-cli and noos-node are held to its defaults",
                path.display()
            );
        }
    }
}

/// A source with only the two lints left out: a function returning a `Result` without an
/// `# Errors` section, and one that can panic without a `# Panics` section.
const LEFT_OUT_ONLY: &str = "\
//! A crate clippy checks with the workspace's lints.

/// Reads a byte.
pub fn parse(text: &str) -> Result<u8, std::num::ParseIntError> {
    text.parse()
}

/// The first byte.
#[must_use]
pub fn first(bytes: &[u8]) -> u8 {
    bytes.first().copied().expect(\"a byte\")
}
";

/// A source with two pedantic lints: `cast_possible_truncation`, and `too_many_lines` in a
/// function of 120 lines.
fn pedantic_source() -> String {
    let mut source = String::from(
        "
/// Half of `value`, cut to 32 bits.
#[must_use]
pub fn half(value: u64) -> u32 {
    (value / 2) as u32
}

/// 120 added to `value`, one at a time.
#[must_use]
pub fn long(value: u64) -> u64 {
    let mut total = value;
",
    );
    for _ in 0..120 {
        source.push_str("    total += 1;\n");
    }
    source.push_str("    total\n}\n");
    source
}

/// A test with a pedantic lint, `cast_possible_truncation`.
const PEDANTIC_TEST: &str = "\
//! Tests of the crate clippy checks.

fn low(value: u64) -> u8 {
    value as u8
}

#[test]
fn keeps_the_low_byte() {
    assert_eq!(low(300), 44);
}
";

/// A crate in a workspace of its own, in a temporary folder, with this workspace's
/// `[workspace.lints.*]` tables, its library `lib`, and its one test `test` if any.
fn probe_crate(lib: &str, test: Option<&str>) -> TempDir {
    let manifest = repo_file("Cargo.toml");
    let mut lints = String::new();
    let mut inside = false;
    for line in manifest.lines() {
        if line.starts_with('[') {
            inside = line.starts_with("[workspace.lints");
        }
        if inside {
            lints.push_str(line);
            lints.push('\n');
        }
    }

    let dir = TempDir::new().expect("create a temporary folder");
    let write = |path: &str, text: &str| {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a file has a folder")).expect("create folder");
        fs::write(&path, text).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    };
    write(
        "Cargo.toml",
        &format!(
            "[workspace]\nresolver = \"3\"\nmembers = [\"probe\"]\n\n\
             [workspace.package]\nedition = \"2024\"\n\n{lints}"
        ),
    );
    write(
        "probe/Cargo.toml",
        "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition.workspace = true\n\
         publish = false\n\n[lints]\nworkspace = true\n",
    );
    write("probe/src/lib.rs", lib);
    if let Some(test) = test {
        write("probe/tests/probe.rs", test);
    }
    dir
}

/// Runs `cargo clippy --all-targets --offline -- -D warnings` on the crate in `dir`, the
/// checks' command but for `--offline`, since the crate has no dependencies and no lock file.
fn clippy(dir: &Path) -> Output {
    let target: PathBuf = dir.join("target");
    Command::new(env!("CARGO"))
        .args([
            "clippy",
            "--all-targets",
            "--offline",
            "--",
            "-D",
            "warnings",
        ])
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", target)
        .output()
        .expect("run cargo clippy")
}

/// The output's stderr, which has clippy's findings.
fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn clippy_fails_on_pedantic_lints_in_sources_but_not_on_the_two_left_out() {
    let left_out_only = probe_crate(LEFT_OUT_ONLY, None);
    let output = clippy(left_out_only.path());
    assert!(
        output.status.success(),
        "clippy passes on functions without `# Errors` or `# Panics` sections:\n{}",
        stderr(&output)
    );

    let pedantic = probe_crate(&format!("{LEFT_OUT_ONLY}{}", pedantic_source()), None);
    let output = clippy(pedantic.path());
    let found = stderr(&output);
    assert!(
        !output.status.success(),
        "clippy fails on pedantic lints in a source:\n{found}"
    );
    for lint in ["cast_possible_truncation", "too_many_lines"] {
        assert!(found.contains(lint), "clippy names {lint}:\n{found}");
    }
    for lint in LEFT_OUT {
        assert!(
            !found.contains(lint),
            "clippy doesn't name {lint}:\n{found}"
        );
    }
}

#[test]
fn clippy_fails_on_pedantic_lints_in_tests() {
    let dir = probe_crate(LEFT_OUT_ONLY, Some(PEDANTIC_TEST));
    let output = clippy(dir.path());
    let found = stderr(&output);
    assert!(
        !output.status.success(),
        "clippy fails on a pedantic lint in a test:\n{found}"
    );
    assert!(
        found.contains("cast_possible_truncation") && found.contains("probe.rs"),
        "clippy names cast_possible_truncation in tests/probe.rs:\n{found}"
    );
}

/// Every Rust file under `dir`, but build output.
fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.expect("read a folder entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                rust_files(&path, files);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

/// Each attribute in a Rust source, `#[...]` or `#![...]`, with the line it starts on.
fn attributes(source: &str) -> Vec<(usize, String)> {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'#' {
            i += 1;
            continue;
        }
        let mut open = i + 1;
        if bytes.get(open) == Some(&b'!') {
            open += 1;
        }
        if bytes.get(open) != Some(&b'[') {
            i += 1;
            continue;
        }
        let mut depth = 0;
        let mut end = open;
        while end < bytes.len() {
            match bytes[end] {
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            end += 1;
        }
        let line = source[..i].matches('\n').count() + 1;
        let text: String = source[i..=end.min(bytes.len() - 1)]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        found.push((line, text));
        i = end + 1;
    }
    found
}

#[test]
fn no_source_in_noos_cli_or_noos_node_turns_a_clippy_lint_off() {
    let mut files = Vec::new();
    for name in LINTED_CRATES {
        rust_files(&repo().join("crates").join(name), &mut files);
    }
    assert!(!files.is_empty(), "noos-cli and noos-node have Rust files");

    let mut offending = Vec::new();
    for path in files {
        let source =
            fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        for (line, text) in attributes(&source) {
            let turns_off = text.contains("allow(") || text.contains("expect(");
            if turns_off && text.contains("clippy::") {
                offending.push(format!("{}:{line}: {text}", path.display()));
            }
        }
    }
    assert!(
        offending.is_empty(),
        "no source allows or expects a clippy lint:\n{}",
        offending.join("\n")
    );
}
