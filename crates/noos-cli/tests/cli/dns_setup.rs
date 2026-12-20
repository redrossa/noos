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

    const SYSTEM: &str = "NOOS_TEST_DNS_SETUP_SYSTEM";

    const WAIT: Duration = Duration::from_secs(10);

    fn run(noos: &mut Noos, args: &[&str]) -> Output {
        noos.reset_args()
            .args(args)
            .output()
            .expect("run the noos binary")
    }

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

    #[derive(Debug, Clone, Copy)]
    enum Refusal {
        WrongPassword,
        Cancelled,
        AtThePrompt,
    }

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

        fn put_on(&self, noos: &mut Noos) {
            let path = std::env::join_paths(std::iter::once(self.dir.path().to_path_buf()).chain(
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
            ))
            .expect("a PATH");
            noos.env("PATH", path);
        }

        fn ran(&self) -> bool {
            self.dir.path().join("runs").exists()
        }
    }

    fn with_system(system: &str, refusal: Refusal) -> (Noos, SudoStub) {
        let mut noos = Noos::new();
        answer_on_a_port_of_its_own(&mut noos);
        let sudo = SudoStub::new(refusal);
        sudo.put_on(&mut noos);
        noos.env(SYSTEM, system);
        (noos, sudo)
    }

    #[track_caller]
    fn no_node(noos: &Noos, what: &str) {
        assert!(!node_running(noos.config()), "{what}: no node is running");
        assert!(
            !noos.config().data_dir.exists(),
            "{what}: no node started, and nothing of noos's was written in {}",
            noos.config().data_dir.display()
        );
    }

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
