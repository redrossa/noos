//! The README's introduction: the tagline above the `---`, and the paragraph between the `---`
//! and `## Getting started`, which says what noos does today and where it's heading.
//!
//! The install commands and the links further down are checked in [`super::install`].

use std::{fs, path::PathBuf, process::Command};

/// The README's top, up to and including the `---` under the tagline, which stays as it is.
const HEAD: &str = "\
# Noös

[![CI][ci-badge]][ci]
[![Release][release-badge]][releases]
[![License: MIT][license-badge]](LICENSE)

Private distributed harness for personal assistant agents

---
";

/// The paragraph between the `---` and `## Getting started`.
const INTRO: &str = "\
Noös (pronounced noo-os) runs on your existing devices, as nodes, and meshes
them into one private network. A network is the set of nodes that trust each
other. The end goal is a harness for personal assistant agents that knows you
well because it runs on your own devices, with your own data and, ideally,
locally run models.";

const GETTING_STARTED: &str = "## Getting started\n";

/// The repo root, where the README is.
fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn readme() -> String {
    // A Windows checkout may have the README with CRLF line endings.
    fs::read_to_string(repo().join("README.md"))
        .expect("read README.md")
        .replace("\r\n", "\n")
}

#[test]
fn readme_intro_is_exactly_the_current_state() {
    let readme = readme();
    let start = readme.find("\n---\n").expect("README.md has a `---`") + "\n---\n".len();
    let end = readme[start..]
        .find(&format!("\n{GETTING_STARTED}"))
        .expect("README.md has `## Getting started` after the `---`")
        + start;
    assert_eq!(readme[start..end].trim(), INTRO);
}

#[test]
fn readme_intro_sits_between_the_tagline_and_getting_started() {
    let readme = readme();
    let expected = format!("{HEAD}\n{INTRO}\n\n{GETTING_STARTED}");
    assert!(
        readme.starts_with(&expected),
        "README.md doesn't start with:\n{expected}"
    );
}

/// rumdl from the PATH, or `None` after saying on stderr why the case checks nothing. mise puts
/// it there for `scripts/checks.sh`; the Gate workflow installs only Rust, so it may be missing.
fn rumdl() -> Option<PathBuf> {
    let name = if cfg!(windows) { "rumdl.exe" } else { "rumdl" };
    let found = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|rumdl| rumdl.is_file())
    });
    if found.is_none() {
        eprintln!("skipped: the Markdown lint needs rumdl, which isn't on the PATH");
    }
    found
}

#[test]
fn rumdl_check_passes() {
    let Some(rumdl) = rumdl() else { return };
    // No cache: the checkout may be mounted read-only.
    let output = Command::new(rumdl)
        .args(["check", "--no-cache", "."])
        .current_dir(repo())
        .output()
        .expect("run rumdl");
    assert!(
        output.status.success(),
        "rumdl check . failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
