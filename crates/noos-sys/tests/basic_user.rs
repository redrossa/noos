//! `noos_sys::basic_user` on real Windows: the programs it starts, and their rights.
#![cfg(windows)]

use std::{
    ffi::OsStr,
    fs::File,
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    sync::Mutex,
};

use noos_sys::basic_user;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE, SetStdHandle};

/// The tests that point this process's standard output elsewhere take turns.
static STDOUT: Mutex<()> = Mutex::new(());

fn system32(name: &str) -> PathBuf {
    Path::new(&std::env::var("SystemRoot").unwrap())
        .join("System32")
        .join(name)
}

/// Run `program` with a basic user's rights, with its standard output in a file; give its exit
/// code and what it printed.
fn run(program: &Path, args: &[&str]) -> (u32, String) {
    let _turn = STDOUT.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out");
    let file = File::create(&path).unwrap();
    // SAFETY: this process's own standard output, swapped for a file that outlives the child's
    // start and put back before anything else uses it; the lock keeps other tests out.
    let before = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    // SAFETY: as above.
    unsafe { SetStdHandle(STD_OUTPUT_HANDLE, file.as_raw_handle()) };
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let started = basic_user::spawn(program, &args);
    // SAFETY: as above.
    unsafe { SetStdHandle(STD_OUTPUT_HANDLE, before) };
    let mut child = started.unwrap();
    assert!(child.id() > 0);
    let code = child.wait().unwrap();
    drop(file);
    (code, std::fs::read_to_string(&path).unwrap())
}

#[test]
fn the_program_runs_and_its_exit_code_comes_back() {
    let (code, _) = run(&system32("cmd.exe"), &["/c", "exit 7"]);
    assert_eq!(code, 7);
}

#[test]
fn the_program_writes_to_the_callers_standard_output() {
    let (code, out) = run(
        &system32("cmd.exe"),
        &["/c", "echo hello from a basic user"],
    );
    assert_eq!(code, 0);
    // The test harness may write its own lines there meanwhile.
    assert!(
        out.lines().any(|l| l.trim() == "hello from a basic user"),
        "{out}"
    );
}

#[test]
fn the_program_has_no_administrator_rights() {
    // Administrators (S-1-5-32-544) only denies, and the integrity level isn't high
    // (S-1-16-12288) or system (S-1-16-16384).
    let (code, groups) = run(&system32("whoami.exe"), &["/groups", "/fo", "csv", "/nh"]);
    assert_eq!(code, 0, "{groups}");
    for line in groups.lines() {
        if line.contains("S-1-5-32-544") {
            assert!(!line.contains("Enabled group"), "{line}");
        }
        assert!(
            !line.contains("S-1-16-12288") && !line.contains("S-1-16-16384"),
            "{line}"
        );
    }
    assert!(
        groups.contains("S-1-16-8192") || groups.contains("S-1-16-4096"),
        "{groups}"
    );
    // Only an administrator may list the sessions: here it's refused.
    let (code, _) = run(&system32("net.exe"), &["session"]);
    assert_ne!(code, 0);
}

#[test]
fn a_program_that_cannot_start_fails_and_names_it() {
    let missing = Path::new(r"C:\no\such\program.exe");
    let err = match basic_user::spawn(missing, &[]) {
        Ok(_) => panic!("started a program that isn't there"),
        Err(err) => err,
    };
    assert!(err.to_string().contains(r"C:\no\such\program.exe"), "{err}");
}
