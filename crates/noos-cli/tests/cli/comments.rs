use std::{
    path::PathBuf,
    process::{Command, Output},
};

use crate::{lints::rust_files, release::repo};

fn sh(script: &str, args: &[PathBuf]) -> Output {
    Command::new("sh")
        .arg(format!("scripts/{script}"))
        .args(args)
        .current_dir(repo())
        .output()
        .unwrap_or_else(|e| panic!("run sh scripts/{script}: {e}"))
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
    rust_files(&repo().join("crates"), &mut files);
    assert!(
        files
            .iter()
            .any(|file| file.starts_with(repo().join("crates/noos-sys"))),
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
