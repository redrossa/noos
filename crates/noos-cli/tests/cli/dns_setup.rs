#[cfg(target_os = "linux")]
mod linux {
    use std::{
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };

    use crate::common::{Noos, node_running};
    use crate::common::{run, stdout_of};
    use crate::dns_lookups::answer_on_a_port_of_its_own;
    use crate::support::outputs::assert_failed;
    use crate::support::sudo::{Refusal, SudoStub};

    const SYSTEM: &str = "NOOS_TEST_DNS_SETUP_SYSTEM";

    const WAIT: Duration = Duration::from_secs(10);

    #[track_caller]
    fn fails(noos: &mut Noos, args: &[&str], stderr: &str) {
        assert_failed(&run(noos, args), args, stderr);
    }

    impl SudoStub {
        fn put_on(&self, noos: &mut Noos) {
            noos.env("PATH", self.path());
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
        command.stdin(Stdio::null());
        let output = sudo.interrupted(command, "dns setup");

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
