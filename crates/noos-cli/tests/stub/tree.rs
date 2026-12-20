#![allow(dead_code)]

use std::{io, path::Path};

pub fn tree_lines(root: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    walk(root, "", &mut lines);
    lines.sort_by(|(a, _), (b, _)| a.as_bytes().cmp(b.as_bytes()));
    lines.into_iter().map(|(_, line)| line).collect()
}

fn walk(dir: &Path, prefix: &str, lines: &mut Vec<(String, String)>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|err| panic!("read {}: {err}", dir.display()));
    for entry in entries {
        let entry = entry.expect("a folder entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = format!("{prefix}{name}");
        let meta = std::fs::symlink_metadata(entry.path()).expect("an entry's metadata");
        let line = if meta.is_symlink() {
            let target = std::fs::read_link(entry.path()).expect("a link's target");
            format!("link {path} -> {}", target.display())
        } else if meta.is_dir() {
            walk(&entry.path(), &format!("{path}/"), lines);
            format!("dir {path}")
        } else {
            let contents = std::fs::read(entry.path()).expect("a file's contents");
            let contents = String::from_utf8_lossy(&contents)
                .escape_debug()
                .to_string();
            format!("file {path} {} {contents}", exec_mark(&meta))
        };
        lines.push((path, line));
    }
}

#[cfg(unix)]
fn exec_mark(meta: &std::fs::Metadata) -> &'static str {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 != 0 {
        "x"
    } else {
        "-"
    }
}

#[cfg(not(unix))]
fn exec_mark(_meta: &std::fs::Metadata) -> &'static str {
    "-"
}

#[cfg(unix)]
pub fn symlink(target: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

#[cfg(windows)]
pub fn symlink(target: &Path, path: &Path) -> io::Result<()> {
    let from = path.parent().unwrap_or(Path::new("")).join(target);
    if from.is_dir() {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    }
}
