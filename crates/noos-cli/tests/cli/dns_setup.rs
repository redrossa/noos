//! `noos dns setup` and `noos dns remove` where nothing of the device changes: on Windows, where
//! they aren't supported yet, and on Linux, where they fail before any change.
//!
//! On macOS and Linux they change the machine, so their tests there are test binaries of their
//! own, `tests/dns_setup` and `tests/dns_setup_linux`, which cargo runs apart from this one.
//!
//! On Windows, the refusal comes before anything else, as `noos expose` refuses a Unix socket
//! there: it starts no node.
//!
//! On Linux, `noos dns setup` checks the system before anything else: it starts no node and runs
//! no `sudo` when systemd-resolved isn't running, `noos: noos dns setup needs systemd-resolved`, or
//! when `nft` isn't installed, `noos: noos dns setup needs nftables`. When both are missing, the
//! first is said, as the issue lists systemd-resolved first. `NOOS_TEST_DNS_SETUP_SYSTEM`, for tests
//! only, stands in for what the system has: a comma-separated list of `systemd-resolved` and
//! `nftables`, in any order, or `none` for neither. Empty, it behaves as unset, and the system
//! itself is checked. Then `noos dns setup` asks for administrator rights with `sudo`, the one
//! first on `PATH`, as on a Mac, before it starts a node; a refused `sudo` fails with `noos: noos
//! dns setup needs administrator rights` and changes nothing. What `sudo` says on stderr is left
//! out.

#[cfg(windows)]
mod windows {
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

    /// With no node running, both fail as not supported and start no node; `noos dns` is still
    /// off.
    #[test]
    fn setup_and_remove_are_not_supported_and_start_no_node() {
        for action in ["setup", "remove"] {
            let mut noos = Noos::new();
            answer_on_a_port_of_its_own(&mut noos);

            not_supported(&mut noos, action);

            assert!(
                !node_running(noos.config()),
                "`noos dns {action}` started no node"
            );
            assert_eq!(
                stdout_of(&mut noos, &["dns"]),
                "off\n",
                "after `noos dns {action}`"
            );
        }
    }

    /// On a running node, `noos dns setup` leaves DNS off, and `noos dns remove` leaves it on:
    /// neither changes anything.
    #[test]
    fn setup_and_remove_change_nothing_on_a_running_node() {
        for (action, before) in [("setup", None), ("remove", Some("on"))] {
            let mut noos = Noos::new();
            let server = answer_on_a_port_of_its_own(&mut noos);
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

            assert!(node_running(noos.config()), "the node is still running");
            assert_eq!(
                stdout_of(&mut noos, &["dns"]),
                shown,
                "`noos dns` after `noos dns {action}`"
            );
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        os::unix::{fs::PermissionsExt, process::CommandExt},
        process::{Command, Output, Stdio},
        thread,
        time::{Duration, Instant},
    };

    use crate::common::{Noos, node_running};
    use crate::dns_lookups::answer_on_a_port_of_its_own;

    /// What stands in for what the system has, for tests only: see the module's documentation.
    const SYSTEM: &str = "NOOS_TEST_DNS_SETUP_SYSTEM";

    /// How long a test waits for something to happen after the command that causes it.
    const WAIT: Duration = Duration::from_secs(10);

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

    /// Run `noos <args>` and expect it to exit 1, print nothing, and say exactly `stderr`.
    #[track_caller]
    fn fails(noos: &mut Noos, args: &[&str], stderr: &str) {
        let output = run(noos, args);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            stderr,
            "`noos {}` said",
            args.join(" ")
        );
        assert_eq!(
            output.status.code(),
            Some(1),
            "`noos {}` exit code",
            args.join(" ")
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "",
            "`noos {}` printed",
            args.join(" ")
        );
    }

    /// How a [`SudoStub`] refuses.
    #[derive(Debug, Clone, Copy)]
    enum Refusal {
        /// It exits 1, as after three wrong passwords.
        WrongPassword,
        /// It is ended by SIGINT, as by Ctrl+C at its prompt.
        Cancelled,
        /// It waits at its prompt until it is interrupted, and then exits 1, as `sudo` does when
        /// Ctrl+C interrupts the terminal's foreground group.
        AtThePrompt,
    }

    /// A `sudo` first on `PATH` that records each run and refuses, saying on stderr what `sudo`
    /// says then.
    struct SudoStub {
        dir: tempfile::TempDir,
    }

    impl SudoStub {
        fn new(refusal: Refusal) -> Self {
            let dir = tempfile::tempdir().expect("a folder for the sudo stub");
            let refuse = match refusal {
                Refusal::WrongPassword => "exit 1",
                Refusal::Cancelled => "kill -INT $$",
                Refusal::AtThePrompt => "trap 'exit 1' INT\nwhile :; do sleep 0.1; done",
            };
            let script = dir.path().join("sudo");
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\necho \"$*\" >> '{}'\necho 'Sorry, try again.' >&2\necho 'sudo: 3 incorrect password attempts' >&2\n{refuse}\n",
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

        /// Whether anything ran it.
        fn ran(&self) -> bool {
            self.dir.path().join("runs").exists()
        }
    }

    /// A run with a stub `sudo` that refuses, and with `system` standing in for what the system
    /// has.
    fn with_system(system: &str, refusal: Refusal) -> (Noos, SudoStub) {
        let mut noos = Noos::new();
        answer_on_a_port_of_its_own(&mut noos);
        let sudo = SudoStub::new(refusal);
        sudo.put_on(&mut noos);
        noos.env(SYSTEM, system);
        (noos, sudo)
    }

    /// Expect `noos` to have started no node, and to have written nothing of noos's: its data
    /// directory isn't there.
    #[track_caller]
    fn no_node(noos: &Noos, what: &str) {
        assert!(!node_running(noos.config()), "{what}: no node is running");
        assert!(
            !noos.config().data_dir.exists(),
            "{what}: no node started, and nothing of noos's was written in {}",
            noos.config().data_dir.display()
        );
    }

    /// Without systemd-resolved running, `noos dns setup` fails with `needs systemd-resolved`,
    /// exit 1, before anything else: it starts no node and asks for no rights. With nftables
    /// missing too, that is still what it says, as systemd-resolved is checked first.
    #[test]
    fn setup_without_systemd_resolved_fails_before_anything_else() {
        for system in ["nftables", "none"] {
            let (mut noos, sudo) = with_system(system, Refusal::WrongPassword);

            fails(
                &mut noos,
                &["dns", "setup"],
                "noos: noos dns setup needs systemd-resolved\n",
            );

            assert!(
                !sudo.ran(),
                "{system}: `noos dns setup` asked for no rights"
            );
            no_node(&noos, system);
        }
    }

    /// Without `nft`, `noos dns setup` fails with `needs nftables`, exit 1, before anything else:
    /// it starts no node and asks for no rights.
    #[test]
    fn setup_without_nftables_fails_before_anything_else() {
        let (mut noos, sudo) = with_system("systemd-resolved", Refusal::WrongPassword);

        fails(
            &mut noos,
            &["dns", "setup"],
            "noos: noos dns setup needs nftables\n",
        );

        assert!(!sudo.ran(), "`noos dns setup` asked for no rights");
        no_node(&noos, "without nftables");
    }

    /// A value of `NOOS_TEST_DNS_SETUP_SYSTEM` it doesn't take fails `noos dns setup` as an
    /// invalid environment variable does, before anything else.
    #[test]
    fn setup_with_an_invalid_system_variable_fails_before_anything_else() {
        for value in ["systemd", "nftables,iptables", "nftables;systemd-resolved"] {
            let (mut noos, sudo) = with_system(value, Refusal::WrongPassword);

            fails(
                &mut noos,
                &["dns", "setup"],
                &format!(
                    "noos: {SYSTEM} is '{value}'; it takes systemd-resolved, nftables, both \
                     separated by a comma, or none\n"
                ),
            );

            assert!(!sudo.ran(), "{value}: `noos dns setup` asked for no rights");
            no_node(&noos, value);
        }
    }

    /// With systemd-resolved and nftables there, `noos dns setup` asks `sudo` for administrator
    /// rights before it starts a node. When `sudo` refuses, as after wrong passwords or when it is
    /// cancelled, it fails with `noos dns setup needs administrator rights`, exit 1, says nothing
    /// of what `sudo` said, and starts no node.
    #[test]
    fn setup_refused_by_sudo_starts_no_node() {
        for system in ["systemd-resolved,nftables", "nftables,systemd-resolved"] {
            for refusal in [Refusal::WrongPassword, Refusal::Cancelled] {
                let (mut noos, sudo) = with_system(system, refusal);

                fails(
                    &mut noos,
                    &["dns", "setup"],
                    "noos: noos dns setup needs administrator rights\n",
                );

                assert!(
                    sudo.ran(),
                    "{system}, {refusal:?}: `noos dns setup` asked sudo"
                );
                no_node(&noos, &format!("{system}, {refusal:?}"));
            }
        }
    }

    /// Wait up to 10 seconds for the first line of `noos dns` to be `first`, and return all it
    /// printed.
    #[track_caller]
    fn until_dns_starts(noos: &mut Noos, first: &str) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            let shown = stdout_of(noos, &["dns"]);
            if shown.lines().next() == Some(first) {
                return shown;
            }
            assert!(
                Instant::now() < deadline,
                "`noos dns` printed:\n{shown}\nexpected it to start with {first:?}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// On a running node, DNS off or on, each failure of `noos dns setup` before the machine is
    /// changed, a missing systemd-resolved, missing nftables and a refused `sudo`, leaves `noos
    /// dns` as it was, and the node running.
    #[test]
    fn setup_failing_on_a_running_node_leaves_dns_as_it_was() {
        let failures = [
            ("nftables", "noos: noos dns setup needs systemd-resolved\n"),
            ("systemd-resolved", "noos: noos dns setup needs nftables\n"),
            (
                "systemd-resolved,nftables",
                "noos: noos dns setup needs administrator rights\n",
            ),
        ];
        for on in [false, true] {
            for (system, said) in failures {
                let mut noos = Noos::new();
                let server = answer_on_a_port_of_its_own(&mut noos);
                if on {
                    assert_eq!(stdout_of(&mut noos, &["dns", "on"]), "");
                }
                let first = if on {
                    format!("on, answering on {server}")
                } else {
                    "off".to_owned()
                };
                let shown = until_dns_starts(&mut noos, &first);
                let sudo = SudoStub::new(Refusal::WrongPassword);
                sudo.put_on(&mut noos);
                noos.env(SYSTEM, system);

                fails(&mut noos, &["dns", "setup"], said);

                assert!(node_running(noos.config()), "{system}: the node still runs");
                assert_eq!(
                    stdout_of(&mut noos, &["dns"]),
                    shown,
                    "{system}, DNS on: {on}: `noos dns` after `noos dns setup`"
                );
            }
        }
    }

    /// Ctrl+C at `sudo`'s prompt, which interrupts the terminal's whole foreground group, noos
    /// with `sudo`, is a refusal: `noos dns setup` fails with `needs administrator rights`, exit
    /// 1, and starts no node.
    #[test]
    fn ctrl_c_at_the_setup_prompt_is_a_refusal() {
        let (mut noos, sudo) = with_system("systemd-resolved,nftables", Refusal::AtThePrompt);
        noos.reset_args().args(["dns", "setup"]);
        let mut command = noos.std_command();
        command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn().expect("run the noos binary");
        let deadline = Instant::now() + WAIT;
        while !sudo.ran() {
            assert!(Instant::now() < deadline, "`noos dns setup` ran sudo");
            thread::sleep(Duration::from_millis(50));
        }
        thread::sleep(Duration::from_millis(500));
        let interrupted = Command::new("kill")
            .args(["-s", "INT", "--", &format!("-{}", child.id())])
            .status()
            .expect("run kill");
        assert!(interrupted.success(), "interrupt the group");
        let output = child.wait_with_output().expect("wait for noos");

        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "noos: noos dns setup needs administrator rights\n",
            "`noos dns setup` said"
        );
        assert_eq!(output.status.code(), Some(1), "`noos dns setup` exit code");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
        no_node(&noos, "interrupted");
    }
}
