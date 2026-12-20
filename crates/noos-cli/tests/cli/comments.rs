use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use crate::release::repo;

fn sh(script: &str, args: &[PathBuf]) -> Output {
    Command::new("sh")
        .arg(format!("scripts/{script}"))
        .args(args)
        .current_dir(repo())
        .output()
        .unwrap_or_else(|e| panic!("run sh scripts/{script}: {e}"))
}

fn rust_files_under(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in
        fs::read_dir(repo().join(dir)).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
    {
        let path = dir.join(entry.expect("read a folder entry").file_name());
        if repo().join(&path).is_dir() {
            rust_files_under(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

fn shown(output: &Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn no_comments_sh_passes_test_no_comments_sh() {
    let output = sh("test-no-comments.sh", &[]);
    assert!(
        output.status.success(),
        "sh scripts/test-no-comments.sh passes:\n{}",
        shown(&output)
    );
}

#[test]
fn no_rust_file_under_crates_has_a_comment() {
    let mut files = Vec::new();
    rust_files_under(Path::new("crates"), &mut files);
    assert!(
        files.iter().any(|file| file.starts_with("crates/noos-sys")),
        "the files include noos-sys's: {files:?}"
    );
    let output = sh("no-comments.sh", &files);
    assert!(
        output.status.success() && output.stdout.is_empty() && output.stderr.is_empty(),
        "sh scripts/no-comments.sh finds no comment in the {} Rust files under crates/:\n{}",
        files.len(),
        shown(&output)
    );
}
