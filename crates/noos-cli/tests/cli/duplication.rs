use std::{
    fmt::Write,
    fs,
    io::ErrorKind,
    path::Path,
    process::{Command, Output},
};

use crate::release::{repo, repo_file};

fn pinned_version() -> String {
    repo_file("mise.toml")
        .lines()
        .find_map(|line| line.strip_prefix("jscpd = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("mise.toml pins jscpd as `jscpd = \"<version>\"`")
        .to_owned()
}

fn jscpd_on_path() -> bool {
    let version = match Command::new("jscpd").arg("--version").output() {
        Ok(output) => output,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            eprintln!("skipped: the duplication checks need jscpd, which isn't on the PATH");
            return false;
        }
        Err(e) => panic!("run jscpd --version: {e}"),
    };
    let found = String::from_utf8_lossy(&version.stdout).trim().to_owned();
    assert_eq!(
        found,
        format!("jscpd {}", pinned_version()),
        "the jscpd on the PATH is the version mise.toml pins"
    );
    true
}

fn report(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!(
        "{}\n--- stdout:\n{stdout}\n--- stderr:\n{stderr}",
        output.status
    )
}

fn jscpd_in(root: &Path) -> Output {
    Command::new("jscpd")
        .current_dir(root)
        .output()
        .unwrap_or_else(|e| panic!("run jscpd in {}: {e}", root.display()))
}

fn clone_of(tokens_per_line: &[usize]) -> String {
    let mut text = String::new();
    for (line, tokens) in tokens_per_line.iter().enumerate() {
        let minus = if tokens % 2 == 1 { "-" } else { "" };
        write!(text, "x{line} = {minus}a").expect("write to a String");
        for k in 0..(tokens - 4) / 2 {
            write!(text, " + y{k}").expect("write to a String");
        }
        text.push_str(";\n");
    }
    text
}

fn min_size() -> String {
    clone_of(&[10, 10, 10, 10, 10])
}

fn file_with(head: &str, clone: &str) -> String {
    format!("{head}\n{clone}")
}

fn scan(files: &[(&str, String)]) -> Output {
    let config = repo_file(".jscpd.json");
    let dir = tempfile::tempdir().expect("a temporary folder");
    fs::write(dir.path().join(".jscpd.json"), config).expect("write .jscpd.json");
    let tree = [
        ("crates/noos-cli/src/lib.rs", "pub fn cli() {}\n".to_owned()),
        (
            "crates/noos-node/src/lib.rs",
            "pub struct Node;\n".to_owned(),
        ),
        (
            "crates/noos-sys/src/lib.rs",
            "pub const SYS: u8 = 1;\n".to_owned(),
        ),
        (
            "vendor/netwatch/src/lib.rs",
            "pub enum Watch {}\n".to_owned(),
        ),
    ];
    for (path, text) in tree.iter().chain(files) {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a file has a folder")).expect("create a folder");
        fs::write(&path, text).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    }
    jscpd_in(dir.path())
}

fn pair(first: &str, second: &str, clone: &str) -> Output {
    scan(&[
        (first, file_with("fn p() {}", clone)),
        (second, file_with("struct Q;", clone)),
    ])
}

fn assert_exits(output: &Output, code: i32, case: &str) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "jscpd exits {code} for {case}: {}",
        report(output)
    );
}

#[test]
fn jscpd_exits_1_on_duplicated_rust_code_under_crates() {
    if !jscpd_on_path() {
        return;
    }
    let clone = min_size();
    for (first, second) in [
        ("crates/noos-cli/src/a.rs", "crates/noos-node/src/b.rs"),
        ("crates/noos-cli/src/a.rs", "crates/noos-cli/tests/cli/b.rs"),
        (
            "crates/noos-node/tests/node/a.rs",
            "crates/noos-node/tests/load/b.rs",
        ),
        (
            "crates/noos-cli/src/deep/er/a.rs",
            "crates/noos-cli/src/deep/er/b.rs",
        ),
        ("crates/noos-new/src/a.rs", "crates/noos-new/tests/b.rs"),
    ] {
        let output = pair(first, second, &clone);
        assert_exits(&output, 1, &format!("a clone in {first} and {second}"));
        let output = scan(&[
            (first, file_with("fn p() {}", &clone)),
            (second, "struct Q;\n".to_owned()),
        ]);
        assert_exits(&output, 0, &format!("{first} and {second} without a clone"));
    }

    let once = format!("fn p() {{}}\n{clone}");
    let output = scan(&[(
        "crates/noos-node/src/a.rs",
        format!("{once}struct Q;\n{clone}"),
    )]);
    assert_exits(&output, 1, "a clone twice in crates/noos-node/src/a.rs");
    let output = scan(&[("crates/noos-node/src/a.rs", once)]);
    assert_exits(&output, 0, "crates/noos-node/src/a.rs without a clone");
}

#[test]
fn jscpd_exits_0_on_duplicates_outside_its_scope() {
    if !jscpd_on_path() {
        return;
    }
    let clone = min_size();
    for (first, second) in [
        ("crates/noos-sys/src/a.rs", "crates/noos-sys/tests/b.rs"),
        ("crates/noos-sys/src/a.rs", "crates/noos-cli/src/b.rs"),
        ("crates/noos-node/src/a.rs", "crates/noos-sys/src/b.rs"),
        ("vendor/netwatch/src/a.rs", "vendor/netwatch/src/b.rs"),
        ("scripts/a.rs", "src/b.rs"),
        (
            "crates/noos-cli/scripts/a.js",
            "crates/noos-cli/scripts/b.js",
        ),
        ("crates/noos-node/src/a.c", "crates/noos-node/src/b.c"),
        (
            "crates/noos-cli/tests/cli/a.txt",
            "crates/noos-cli/tests/cli/b.txt",
        ),
    ] {
        let output = pair(first, second, &clone);
        assert_exits(&output, 0, &format!("a clone in {first} and {second}"));
    }
}

#[test]
fn jscpd_takes_its_default_minimum_size_of_50_tokens_and_5_lines() {
    if !jscpd_on_path() {
        return;
    }
    let (cli, node) = ("crates/noos-cli/src/a.rs", "crates/noos-node/src/b.rs");
    for (clone, code, case) in [
        (min_size(), 1, "a clone of 50 tokens over 5 lines"),
        (
            clone_of(&[6, 6, 6, 6, 6, 6, 6, 8]),
            1,
            "a clone of 50 tokens over 8 lines",
        ),
        (
            clone_of(&[6, 6, 6, 6, 6, 6, 6, 7]),
            0,
            "a clone of 49 tokens over 8 lines",
        ),
        (
            clone_of(&[16, 16, 14, 14]),
            0,
            "a clone of 60 tokens over 4 lines",
        ),
    ] {
        let output = pair(cli, node, &clone);
        assert_exits(&output, code, case);
    }
}

#[test]
fn jscpd_finds_no_duplicated_code_in_the_repository() {
    if !jscpd_on_path() {
        return;
    }
    assert!(
        repo().join(".jscpd.json").is_file(),
        ".jscpd.json is at the repository's root"
    );
    let output = jscpd_in(&repo());
    assert_exits(&output, 0, "the repository");
}

#[test]
fn jscpd_json_looks_for_rust_under_crates_outside_noos_sys_and_exits_1() {
    let path = repo().join(".jscpd.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let config: serde_json::Value = serde_json::from_str(&text).expect(".jscpd.json is JSON");
    assert_eq!(
        config,
        serde_json::json!({
            "path": ["crates"],
            "format": ["rust"],
            "ignore": ["crates/noos-sys/**"],
            "exitCode": 1,
        }),
        ".jscpd.json looks for Rust under crates/ outside noos-sys, with jscpd's default \
         minimum size, and exits 1 on a clone"
    );
}
