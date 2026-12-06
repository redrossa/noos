//! `noos run` without a node ID: a command run on whichever node has room for it, this node in the
//! current folder when it fits, and otherwise a member in a copy of it.
//!
//! The command is `noos-test-run` (see `tests/stub/run.rs`). On Linux, the nodes run on machines
//! the tests make, as in [`crate::resources`], so what each has free is known.

use std::{
    io::Write,
    path::Path,
    process::{Output, Stdio},
};

use tempfile::TempDir;

use crate::{
    common::{Noos, node_id, test_run_program},
    run::{Pair, RUN_FAILURE, assert_run_failure, log_lines},
};

/// What `noos run` says when no node fits.
const NO_ROOM: &str = "no node has room for this command";

/// The usage line of `noos run`, which its usage errors print.
const USAGE: &str = "Usage: noos run [OPTIONS] [NODE_ID] -- <COMMAND>...";

/// A variable only the `noos run` command has, not the node it talks to.
const COMMAND_VAR: &str = "NOOS_TEST_RUN_COMMAND";

/// A folder to run in, with `a.txt`.
fn folder() -> TempDir {
    let dir = tempfile::tempdir().expect("a folder to run in");
    std::fs::write(dir.path().join("a.txt"), "alpha").expect("a file");
    dir
}

/// `noos run <options> -- noos-test-run <steps>` on `noos`, in `dir`, ready to run.
fn anywhere<'a>(noos: &'a mut Noos, dir: &Path, options: &[&str], steps: &[&str]) -> &'a mut Noos {
    noos.current_dir(dir)
        .reset_args()
        .arg("run")
        .args(options)
        .arg("--")
        .arg(test_run_program())
        .args(steps)
}

/// Run it, and wait for it.
fn run_anywhere(noos: &mut Noos, dir: &Path, options: &[&str], steps: &[&str]) -> Output {
    anywhere(noos, dir, options, steps)
        .output()
        .expect("run noos run")
}

/// Whether `a` and `b` are the same folder.
fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Expect `output` to be a command's success, nothing said on stderr, and return its stdout lines.
fn ran(output: &Output) -> Vec<String> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(output.stderr.is_empty(), "said nothing: {stderr}");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// With no requirements this node always fits, so in a network whose member would take the run,
/// the command runs here: in the current folder itself, with this command's environment, input,
/// output and exit code, and with nothing in either node's `runs.log`.
#[test]
fn without_a_node_id_it_runs_here_in_the_current_folder() {
    let mut pair = Pair::start();
    let dir = folder();

    let mut child = anywhere(
        pair.here.env(COMMAND_VAR, "set for noos run"),
        dir.path(),
        &[],
        &[
            "cwd",
            "env",
            COMMAND_VAR,
            "write",
            "b.txt",
            "beta",
            "cat",
            "err",
            "oops",
            "exit",
            "3",
        ],
    )
    .std_command()
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("start noos run");
    let mut stdin = child.stdin.take().expect("piped stdin");
    stdin.write_all(b"typed in\n").expect("write stdin");
    drop(stdin);
    let output = child.wait_with_output().expect("wait for noos run");

    assert_eq!(output.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&output.stderr), "oops\n");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{stdout}");
    assert!(
        same_dir(Path::new(lines[0]), dir.path()),
        "ran in {}",
        lines[0]
    );
    assert_eq!(lines[1], "set for noos run");
    assert_eq!(lines[2], "typed in");
    // Written in the folder itself, while it ran.
    assert_eq!(
        std::fs::read_to_string(dir.path().join("b.txt")).expect("b.txt"),
        "beta"
    );
    assert_eq!(pair.there_log(), Vec::<String>::new());
    assert_eq!(log_lines(pair.here.config()), Vec::<String>::new());
}

/// Outside a network, the command runs on this node, which also starts it.
#[test]
fn outside_a_network_it_runs_here() {
    let dir = folder();
    let mut noos = Noos::new();

    let lines = ran(&run_anywhere(
        &mut noos,
        dir.path(),
        &[],
        &["cwd", "out", "done"],
    ));

    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        same_dir(Path::new(&lines[0]), dir.path()),
        "ran in {}",
        lines[0]
    );
    assert_eq!(lines[1], "done");
}

/// When nothing has room, outside a network or in one, it fails, and nothing runs.
#[test]
fn when_no_node_has_room_it_fails() {
    let mut pair = Pair::start();
    let mut alone = Noos::new();
    let dir = folder();
    let marker = dir.path().join("ran");
    let marker = marker.to_str().expect("a UTF-8 path");

    for options in [
        &["--memory", "1024TiB"][..],
        &["--gpu-memory", "1024TiB"],
        &["--cpus", "1000000"],
        &["--cpus", "1", "--memory", "1024TiB"],
    ] {
        for noos in [&mut pair.here, &mut alone] {
            let output = run_anywhere(noos, dir.path(), options, &["pid", marker]);
            assert_run_failure(&output, NO_ROOM);
        }
    }

    assert!(!dir.path().join("ran").exists(), "the command did not run");
    assert_eq!(pair.there_log(), Vec::<String>::new());
}

/// A command this node can't start is reported with this node's ID, as a member's would be.
#[test]
fn a_command_this_node_cannot_start_is_reported_with_its_id() {
    let dir = folder();
    let mut noos = Noos::new();
    let missing = if cfg!(windows) {
        r"C:\no\such\program.exe"
    } else {
        "/no/such/program"
    };

    let output = noos
        .current_dir(dir.path())
        .args(["run", "--", missing, "arg"])
        .output()
        .expect("run noos run");

    let this = node_id(noos.config());
    assert_run_failure(&output, &format!("{this} could not start {missing}"));
}

/// Requirements that aren't valid, or that go with a node ID, and `--here` without one, are usage
/// errors, which exit 255 like every other failure of `noos run`.
#[test]
fn invalid_requirements_are_usage_errors_that_exit_255() {
    let id = crate::common::STRANGER_HEX;
    let refused: &[&[&str]] = &[
        &["--cpus", "0"],
        &["--cpus", "1.5"],
        &["--cpus", "x"],
        &["--memory", "16"],
        &["--memory", "16GB"],
        &["--memory", "1.5GiB"],
        &["--gpu-memory", "16 GiB"],
        &["--gpu-memory", "-1GiB"],
        &["--cpus", "1", id],
        &[id, "--memory", "1GiB"],
        &[id, "--gpu-memory", "1GiB"],
        &["--here"],
    ];

    for options in refused {
        let output = Noos::new()
            .arg("run")
            .args(*options)
            .args(["--", "x"])
            .output()
            .expect("run noos run");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(RUN_FAILURE),
            "{options:?}: {stderr}"
        );
        assert!(output.stdout.is_empty());
        assert!(stderr.starts_with("error: "), "{stderr}");
        assert!(
            stderr.ends_with("For more information, try '--help'.\n"),
            "{stderr}"
        );
    }
}

/// `noos run --help` describes the requirements.
#[test]
fn help_describes_the_requirements() {
    let output = Noos::new()
        .args(["run", "--help"])
        .output()
        .expect("run noos run --help");
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);

    for (flag, description) in [
        ("--cpus <N>", "Free threads the command needs"),
        ("--memory <SIZE>", "Free memory the command needs"),
        (
            "--gpu-memory <SIZE>",
            "Free memory the command needs on one GPU",
        ),
    ] {
        let at = help
            .find(flag)
            .unwrap_or_else(|| panic!("{flag} in\n{help}"));
        let after: String = help[at + flag.len()..]
            .split("\n\n")
            .next()
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(after, description, "{help}");
    }
    assert!(help.contains(USAGE), "{help}");
}

/// A command run here is stopped by SIGTERM and Ctrl+C, which `noos run` exits 143 and 130 with,
/// and one a signal ends exits 128 + its number.
#[cfg(unix)]
#[test]
fn a_command_run_here_stops_and_exits_as_with_a_member() {
    let dir = folder();
    let mut noos = Noos::new();

    let output = run_anywhere(&mut noos, dir.path(), &[], &["signal", "9"]);
    assert_eq!(output.status.code(), Some(137));
    assert!(output.stderr.is_empty());

    for (signal, code) in [("TERM", 143), ("INT", 130)] {
        let pid_file = dir.path().join(format!("pid-{signal}"));
        let pid_path = pid_file.to_str().expect("a UTF-8 path").to_owned();
        let mut running = anywhere(
            &mut noos,
            dir.path(),
            &[],
            &["pid", &pid_path, "out", "ready", "sleep", "60"],
        )
        .spawn();
        assert_eq!(running.stdout_line(), "ready");
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("the command's pid")
            .parse()
            .expect("a pid");

        running.signal(signal);
        let status = running.wait();

        assert_eq!(status.code(), Some(code), "after SIG{signal}");
        crate::common::wait_until("the command to be gone", || {
            std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| !status.success())
        });
    }
}

/// Nodes on machines the tests make, whose free memory, threads and GPU memory are known.
#[cfg(target_os = "linux")]
mod machines {
    use noos_node::NodeId;
    use tempfile::TempDir;

    use super::{NO_ROOM, folder, ran, run_anywhere, same_dir};
    use crate::{
        common::{Inviter, LocalNode, Noos, node_id},
        resources::{MEASURED_WITHIN, MEMBER_WITHIN, Machine, allowed_cpus, until_shown},
        run::{assert_run_failure, log_lines},
    };

    /// A [`Machine::full`] with `kib` KiB of memory available, as `/proc/meminfo` says.
    fn machine(model: &str, kib: u64) -> Machine {
        let machine = Machine::full(model);
        machine.file(
            "/proc/meminfo",
            &format!("MemTotal:       99999999 kB\nMemAvailable:   {kib} kB\n"),
        );
        machine
    }

    /// The `free` line `noos resources` shows for `gib` GiB.
    fn free_line(gib: &str) -> String {
        format!("\n  free    {gib} GiB\n")
    }

    /// This node, with 19.5 GiB free, and two members: `most` with 40 GiB free and `next` with
    /// 30 GiB, once this node has measured its usage and both members' have arrived.
    ///
    /// Its fields go in the order they stop: the nodes before their machines.
    struct Network {
        here: Noos,
        most: Inviter,
        next: LocalNode,
        _here_dir: TempDir,
        _next_dir: TempDir,
        _machines: [Machine; 3],
    }

    impl Network {
        fn start() -> Self {
            let machines = [
                machine("Here CPU", 20_447_232),
                machine("Most CPU", 41_943_040),
                machine("Next CPU", 31_457_280),
            ];
            let most = Inviter::spawn_with(|config| machines[1].host_config(config));
            let next_dir = tempfile::tempdir().expect("next's NOOS_HOME");
            let next = LocalNode::in_dir_with(&next_dir, |config| machines[2].host_config(config));
            next.join(&most);
            let here_dir = tempfile::tempdir().expect("here's NOOS_HOME");
            let mut here = Noos::in_dir(&here_dir);
            machines[0]
                .host(here.args(["join", &most.invite().to_string()]))
                .assert()
                .success();

            until_shown(&mut here, MEMBER_WITHIN, "every node's usage", |shown| {
                shown.contains(&free_line("19.5"))
                    && shown.contains(&free_line("40.0"))
                    && shown.contains(&free_line("30.0"))
            });

            Self {
                here,
                most,
                next,
                _here_dir: here_dir,
                _next_dir: next_dir,
                _machines: machines,
            }
        }

        fn here_id(&self) -> NodeId {
            node_id(self.here.config())
        }
    }

    /// The lines of `runs.log` that say `node` started a run.
    fn started(config: &noos_node::Config, node: NodeId) -> Vec<String> {
        log_lines(config)
            .into_iter()
            .filter(|line| line.split(' ').nth(1) == Some(&node.to_string()))
            .filter(|line| line.split(' ').nth(2) == Some("started"))
            .collect()
    }

    /// This node runs a command it has room for, even when a member has more. When it hasn't, the
    /// fitting member with the most free memory runs it, in a copy of the current folder whose
    /// changes come back, as `noos run <NODE_ID> --here` would, and nothing says which node it was.
    #[test]
    fn it_runs_here_when_this_node_fits_and_otherwise_on_the_member_with_most_free_memory() {
        let mut net = Network::start();
        net.most.node().accept_runs(net.here_id());
        net.next.accept_runs(net.here_id());
        let here_id = net.here_id();
        let dir = folder();

        // 19.5 GiB is 19968 MiB, to the byte.
        let lines = ran(&run_anywhere(
            &mut net.here,
            dir.path(),
            &["--memory", "19968MiB"],
            &["cwd"],
        ));
        assert!(same_dir(std::path::Path::new(&lines[0]), dir.path()));
        assert_eq!(started(net.most.config(), here_id), Vec::<String>::new());

        let lines = ran(&run_anywhere(
            &mut net.here,
            dir.path(),
            &["--memory", "19969MiB"],
            &["cwd", "write", "b.txt", "beta"],
        ));
        assert_eq!(lines.len(), 1, "only the command's output: {lines:?}");
        assert!(
            !same_dir(std::path::Path::new(&lines[0]), dir.path()),
            "in a copy"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).expect("brought back"),
            "beta"
        );
        assert_eq!(started(net.most.config(), here_id).len(), 1);
        assert_eq!(started(net.next.config(), here_id), Vec::<String>::new());

        // Only `next` and `most` have 30 GiB free, and `most` has more.
        ran(&run_anywhere(
            &mut net.here,
            dir.path(),
            &["--memory", "30GiB"],
            &[],
        ));
        assert_eq!(started(net.most.config(), here_id).len(), 2);
        assert_eq!(started(net.next.config(), here_id), Vec::<String>::new());
    }

    /// A member that doesn't accept the run is passed over for the next fitting node, and when
    /// none is left the error is the last member's.
    #[test]
    fn it_passes_over_members_that_do_not_accept_it() {
        let mut net = Network::start();
        let here_id = net.here_id();
        let (most, next) = (net.most.id(), net.next.id());
        let dir = folder();

        // Neither accepts: `next` was tried last.
        let output = run_anywhere(&mut net.here, dir.path(), &["--memory", "25GiB"], &[]);
        assert_run_failure(
            &output,
            &format!("{next} does not accept noos run from this node"),
        );
        // Only `most` fits.
        let output = run_anywhere(&mut net.here, dir.path(), &["--memory", "35GiB"], &[]);
        assert_run_failure(
            &output,
            &format!("{most} does not accept noos run from this node"),
        );

        net.next.accept_runs(here_id);
        let lines = ran(&run_anywhere(
            &mut net.here,
            dir.path(),
            &["--memory", "25GiB"],
            &["out", "on next"],
        ));
        assert_eq!(lines, ["on next"]);
        assert_eq!(started(net.next.config(), here_id).len(), 1);
        assert_eq!(started(net.most.config(), here_id), Vec::<String>::new());

        let output = run_anywhere(&mut net.here, dir.path(), &["--memory", "41GiB"], &[]);
        assert_run_failure(&output, NO_ROOM);
    }

    /// Outside a network, this node runs the command when it fits each requirement given, by its
    /// free threads, its free memory to the byte and its GPU's free memory, and otherwise there is
    /// no room.
    #[test]
    fn outside_a_network_it_runs_here_only_when_this_node_fits() {
        let machine = machine("Here CPU", 20_447_232);
        let mut here = Noos::new();
        machine.host(here.arg("start")).assert().success();
        // A quarter of each CPU's ticks used.
        machine.stat(|_| [200, 0, 50, 650, 100, 0, 0, 0, 0, 0]);
        until_shown(&mut here, MEASURED_WITHIN, "the node measured", |shown| {
            shown.contains("\n  busy    25%\n") && shown.contains(&free_line("19.5"))
        });
        let free_threads = (u64::from(allowed_cpus()) * 3 / 4).to_string();
        let too_many = (u64::from(allowed_cpus()) * 3 / 4 + 1).to_string();
        let dir = folder();

        for fits in [
            &["--memory", "19968MiB"][..],
            &["--gpu-memory", "22GiB"],
            &["--cpus", &free_threads],
            &["--cpus", "1", "--memory", "1GiB", "--gpu-memory", "1GiB"],
        ] {
            let lines = ran(&run_anywhere(&mut here, dir.path(), fits, &["out", "ran"]));
            assert_eq!(lines, ["ran"], "{fits:?}");
        }
        for too_much in [
            &["--memory", "19969MiB"][..],
            &["--gpu-memory", "23GiB"],
            &["--cpus", &too_many],
        ] {
            let output = run_anywhere(&mut here, dir.path(), too_much, &[]);
            assert_run_failure(&output, NO_ROOM);
        }
    }

    /// A value the node can't measure never fits a requirement given, however small, and one
    /// that isn't given still fits.
    #[test]
    fn an_unknown_value_never_fits() {
        let machine = Machine::full("Here CPU");
        machine.file("/proc/meminfo", "MemTotal:       32734504 kB\n");
        let mut here = Noos::new();
        machine.host(here.arg("start")).assert().success();
        until_shown(&mut here, MEASURED_WITHIN, "the node measured", |shown| {
            shown.contains("\n  free    unknown\n") && shown.contains(" GiB free\n")
        });
        let dir = folder();

        let output = run_anywhere(&mut here, dir.path(), &["--memory", "0B"], &[]);
        assert_run_failure(&output, NO_ROOM);
        let lines = ran(&run_anywhere(
            &mut here,
            dir.path(),
            &["--gpu-memory", "1GiB"],
            &["out", "ran"],
        ));
        assert_eq!(lines, ["ran"]);
    }
}
