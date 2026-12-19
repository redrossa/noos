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

const ADMINISTRATORS: &str = "S-1-5-32-544";
const HIGH_INTEGRITY: &str = "S-1-16-12288";
const SYSTEM_INTEGRITY: &str = "S-1-16-16384";
const MEDIUM_INTEGRITY: &str = "S-1-16-8192";
const LOW_INTEGRITY: &str = "S-1-16-4096";
const ADMINISTRATORS_ONLY_COMMAND: [&str; 1] = ["session"];

static STDOUT_SWAPS_TAKE_TURNS: Mutex<()> = Mutex::new(());

fn system32(name: &str) -> PathBuf {
    Path::new(&std::env::var("SystemRoot").unwrap())
        .join("System32")
        .join(name)
}

fn run_as_basic_user_capturing_stdout(program: &Path, args: &[&str]) -> (u32, String) {
    let _turn = STDOUT_SWAPS_TAKE_TURNS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out");
    let file = File::create(&path).unwrap();
    // SAFETY: this process's own standard output, swapped for a file until the child starts, other tests locked out.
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
    let (code, _) = run_as_basic_user_capturing_stdout(&system32("cmd.exe"), &["/c", "exit 7"]);
    assert_eq!(code, 7);
}

#[test]
fn the_program_writes_to_the_callers_standard_output() {
    let (code, out) = run_as_basic_user_capturing_stdout(
        &system32("cmd.exe"),
        &["/c", "echo hello from a basic user"],
    );
    assert_eq!(code, 0);
    let harness_lines_may_interleave = out.lines().any(|l| l.trim() == "hello from a basic user");
    assert!(harness_lines_may_interleave, "{out}");
}

#[test]
fn the_program_has_no_administrator_rights() {
    let (code, groups) = run_as_basic_user_capturing_stdout(
        &system32("whoami.exe"),
        &["/groups", "/fo", "csv", "/nh"],
    );
    assert_eq!(code, 0, "{groups}");
    for line in groups.lines() {
        if line.contains(ADMINISTRATORS) {
            assert!(!line.contains("Enabled group"), "{line}");
        }
        assert!(
            !line.contains(HIGH_INTEGRITY) && !line.contains(SYSTEM_INTEGRITY),
            "{line}"
        );
    }
    assert!(
        groups.contains(MEDIUM_INTEGRITY) || groups.contains(LOW_INTEGRITY),
        "{groups}"
    );
    let (code, _) =
        run_as_basic_user_capturing_stdout(&system32("net.exe"), &ADMINISTRATORS_ONLY_COMMAND);
    assert_ne!(code, 0);
}

#[test]
fn a_program_that_cannot_start_fails_and_names_it() {
    let missing = Path::new(r"C:\no\such\program.exe");
    let Err(err) = basic_user::spawn(missing, &[]) else {
        panic!("started a program that isn't there")
    };
    assert!(err.to_string().contains(r"C:\no\such\program.exe"), "{err}");
}
