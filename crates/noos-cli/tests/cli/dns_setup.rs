//! `noos dns setup` and `noos dns remove` where they aren't supported yet: Linux and Windows.
//!
//! On macOS they change the machine, so their tests there are a test binary of their own,
//! `tests/dns_setup`, which cargo runs apart from this one.
//!
//! Choices the issue leaves open, made here, as `noos expose` refuses a Unix socket on Windows:
//! the refusal comes before anything else, so it starts no node, and on Linux it runs no `sudo`,
//! which a stub first on `PATH` would record.

use std::{
    process::Output,
    thread,
    time::{Duration, Instant},
};

use crate::common::{Noos, node_running};
use crate::dns_lookups::answer_on_a_port_of_its_own;

/// What `noos <args>` exited with, printed and said.
fn run(noos: &mut Noos, args: &[&str]) -> Output {
    noos.reset_args()
        .args(args)
        .output()
        .expect("run the noos binary")
}

/// Run `noos <args>` and expect it to exit 0 and say nothing on stderr. Returns its stdout.
#[track_caller]
fn stdout_of(noos: &mut Noos, args: &[&str]) -> String {
    let output = run(noos, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "`noos {}` failed: {stderr}",
        args.join(" ")
    );
    assert_eq!(stderr, "", "`noos {}` said something", args.join(" "));
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

/// Expect `noos dns <action>` to fail as not supported: exit 1, nothing on stdout, and exactly
/// `noos: noos dns <action> is not supported on this system yet` on stderr.
#[track_caller]
fn not_supported(noos: &mut Noos, action: &str) {
    let output = run(noos, &["dns", action]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("noos: noos dns {action} is not supported on this system yet\n"),
        "`noos dns {action}` said"
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "`noos dns {action}` exit code"
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "",
        "`noos dns {action}` printed"
    );
}

/// A `sudo` first on `PATH` that records every run in a file and refuses, for the tests that check
/// nothing runs it.
#[cfg(unix)]
struct SudoStub {
    dir: tempfile::TempDir,
}

#[cfg(unix)]
impl SudoStub {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("a folder for the sudo stub");
        let script = dir.path().join("sudo");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nexit 1\n",
                dir.path().join("runs").display()
            ),
        )
        .expect("write the sudo stub");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("make the sudo stub runnable");
        Self { dir }
    }

    /// Give `noos` a `PATH` with this stub first.
    fn put_on(&self, noos: &mut Noos) {
        let path = std::env::join_paths(std::iter::once(self.dir.path().to_path_buf()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .expect("a PATH");
        noos.env("PATH", path);
    }

    /// The arguments of every run, one line each.
    fn runs(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("runs")).unwrap_or_default()
    }
}

/// With no node running, both fail as not supported, start no node, and run no `sudo`; `noos dns`
/// is still off.
#[test]
fn setup_and_remove_are_not_supported_and_start_no_node() {
    for action in ["setup", "remove"] {
        let mut noos = Noos::new();
        answer_on_a_port_of_its_own(&mut noos);
        #[cfg(unix)]
        let sudo = SudoStub::new();
        #[cfg(unix)]
        sudo.put_on(&mut noos);

        not_supported(&mut noos, action);

        assert!(
            !node_running(noos.config()),
            "`noos dns {action}` started no node"
        );
        #[cfg(unix)]
        assert_eq!(sudo.runs(), "", "`noos dns {action}` ran sudo");
        assert_eq!(
            stdout_of(&mut noos, &["dns"]),
            "off\n",
            "after `noos dns {action}`"
        );
    }
}

/// On a running node, `noos dns setup` leaves DNS off, and `noos dns remove` leaves it on: neither
/// changes anything.
#[test]
fn setup_and_remove_change_nothing_on_a_running_node() {
    for (action, before) in [("setup", None), ("remove", Some("on"))] {
        let mut noos = Noos::new();
        let server = answer_on_a_port_of_its_own(&mut noos);
        #[cfg(unix)]
        let sudo = SudoStub::new();
        #[cfg(unix)]
        sudo.put_on(&mut noos);
        if let Some(before) = before {
            assert_eq!(stdout_of(&mut noos, &["dns", before]), "");
        }
        let first = if before.is_some() {
            format!("on, answering on {server}")
        } else {
            "off".to_owned()
        };
        // The node answers within 10 seconds of DNS going on.
        let deadline = Instant::now() + Duration::from_secs(10);
        let shown = loop {
            let shown = stdout_of(&mut noos, &["dns"]);
            if shown.lines().next() == Some(first.as_str()) {
                break shown;
            }
            assert!(
                Instant::now() < deadline,
                "before `noos dns {action}`, `noos dns` printed:\n{shown}"
            );
            thread::sleep(Duration::from_millis(50));
        };

        not_supported(&mut noos, action);

        #[cfg(unix)]
        assert_eq!(sudo.runs(), "", "`noos dns {action}` ran sudo");
        assert!(node_running(noos.config()), "the node is still running");
        assert_eq!(
            stdout_of(&mut noos, &["dns"]),
            shown,
            "`noos dns` after `noos dns {action}`"
        );
    }
}
