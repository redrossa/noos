//! `noos resources`, end to end: the blocks it prints, one per node, and what it says when
//! there is no node to ask.
//!
//! Every node here runs on a machine a test made: system files inside a `NOOS_TEST_ROOT`,
//! and stand-ins for the tools a node runs, as shell scripts in a directory that is the
//! node's whole `PATH`. A tool a test does not write is a tool the machine does not have,
//! so nothing here depends on the machine the tests run on, except the CPUs the test
//! process may run on, which is what a node counts as its threads.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use noos_cli::format_size;
use noos_node::{Config, ENV_TEST_ROOT, NodeId};
use tempfile::TempDir;

use crate::common::{
    Inviter, Noos, SilentMember, help_section, node_id, node_running, noos, seed_network,
};

/// The model every full machine here has, unless a test names another.
const MODEL: &str = "Intel(R) Core(TM) i7-8850H CPU @ 2.60GHz";

/// How long a member may take to show another's hardware, and a little for the command.
const WITHIN: Duration = Duration::from_secs(12);

/// A machine for one node: a test root and a tools directory.
pub(crate) struct Machine {
    dir: TempDir,
}

impl Machine {
    /// A machine with nothing on it: no system files and no tools.
    fn bare() -> Machine {
        let dir = tempfile::tempdir().expect("a temp dir for a machine");
        fs::create_dir_all(dir.path().join("root")).expect("a test root");
        fs::create_dir_all(dir.path().join("bin")).expect("a tools dir");
        Machine { dir }
    }

    /// A whole machine: an `x86_64` Linux box whose CPU is `model`, with 6 cores of 2 threads,
    /// 31.2 GiB of memory of which 19.5 GiB is available, two disks and one GPU with 22.5 GiB
    /// of its 24.0 GiB free.
    ///
    /// Every CPU this test process may run on has a topology, so a node started from it can
    /// count its cores: CPU `n` is core `n % 6`. Each has the ticks [`STAT_START`] in
    /// `/proc/stat`, which stay the same until a test changes them.
    pub(crate) fn full(model: &str) -> Machine {
        let machine = Machine::bare();
        machine.tool("uname", "[ \"$*\" = -m ] || exit 9\necho x86_64");
        machine.file(
            "/proc/cpuinfo",
            &format!(
                "processor\t: 0\nmodel name\t: {model}\n\nprocessor\t: 1\nmodel name\t: {model}\n"
            ),
        );
        machine.file("/sys/devices/system/cpu/online", "0-11\n");
        let last = allowed_cpu_list().into_iter().max().unwrap_or(0);
        for cpu in 0..=last.max(11) {
            let dir = format!("/sys/devices/system/cpu/cpu{cpu}/topology");
            machine.file(&format!("{dir}/physical_package_id"), "0\n");
            machine.file(&format!("{dir}/core_id"), &format!("{}\n", cpu % 6));
        }
        machine.stat(|_| [0; 10]);
        machine.file(
            "/proc/meminfo",
            "MemTotal:       32734504 kB\nMemFree:  10 kB\nMemAvailable:   20447232 kB\n",
        );
        machine.file(
            "/proc/self/mountinfo",
            "22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw\n\
             23 22 8:1 / /data rw,relatime shared:2 - ext4 /dev/sda1 rw\n\
             25 22 0:5 / /proc rw - proc proc rw\n",
        );
        machine.dir_at("/data");
        machine.dir_at("/proc");
        machine.df(&[("/", 512_110_190_592), ("/data", 1_000_204_886_016)]);
        machine.nvidia_smi(&[("NVIDIA GeForce RTX 4090", "24564", "23040")]);
        machine
    }

    /// A `/proc/stat` whose line for each CPU of a [`Machine::full`] has the ticks
    /// [`STAT_START`] plus what `added` gives for that CPU, and whose aggregate `cpu` line has
    /// their sum.
    pub(crate) fn stat(&self, added: impl Fn(u32) -> [u64; 10]) {
        use std::fmt::Write as _;
        let last = allowed_cpu_list().into_iter().max().unwrap_or(0).max(11);
        let mut lines = Vec::new();
        let mut total = [0u64; 10];
        for cpu in 0..=last {
            let ticks: Vec<u64> = STAT_START
                .iter()
                .zip(added(cpu))
                .map(|(start, more)| start + more)
                .collect();
            for (sum, tick) in total.iter_mut().zip(&ticks) {
                *sum += tick;
            }
            let ticks: Vec<String> = ticks.iter().map(u64::to_string).collect();
            lines.push(format!("cpu{cpu} {}", ticks.join(" ")));
        }
        let total: Vec<String> = total.iter().map(u64::to_string).collect();
        let mut text = format!("cpu {}\n", total.join(" "));
        for line in lines {
            let _ = writeln!(text, "{line}");
        }
        text.push_str("ctxt 1234\n");
        self.file("/proc/stat", &text);
    }

    /// An `nvidia-smi` that lists `gpus`, each as its name, total and free MiB, to the
    /// queries a node makes, and fails for anything else.
    fn nvidia_smi(&self, gpus: &[(&str, &str, &str)]) {
        let hardware: Vec<String> = gpus
            .iter()
            .map(|(name, total, _)| format!("'{name}, {total}'"))
            .collect();
        let usage: Vec<String> = gpus
            .iter()
            .map(|(name, total, free)| format!("'{name}, {total}, {free}'"))
            .collect();
        self.tool(
            "nvidia-smi",
            &format!(
                "case \"$*\" in\n\
                 '--query-gpu=name,memory.total --format=csv,noheader,nounits') printf '%s\\n' {};;\n\
                 '--query-gpu=name,memory.total,memory.free --format=csv,noheader,nounits') printf '%s\\n' {};;\n\
                 *) exit 9;;\nesac",
                hardware.join(" "),
                usage.join(" "),
            ),
        );
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    /// Write the system file `path` (absolute, as a node names it) inside the root.
    pub(crate) fn file(&self, path: &str, contents: &str) {
        let at = self.root().join(path.trim_start_matches('/'));
        fs::create_dir_all(at.parent().expect("a parent")).expect("the file's directory");
        fs::write(at, contents).expect("write a system file");
    }

    /// Make `path` a directory inside the root.
    fn dir_at(&self, path: &str) {
        fs::create_dir_all(self.root().join(path.trim_start_matches('/'))).expect("a dir");
    }

    /// A tool named `name` that runs `script` with `/bin/sh`.
    fn tool(&self, name: &str, script: &str) {
        write_tool(&self.bin(), name, script);
    }

    /// A `df -B1` that knows the sizes in `sizes`, in bytes, and fails for anything else.
    fn df(&self, sizes: &[(&str, u64)]) {
        use std::fmt::Write as _;
        let mut script = String::from("[ \"$1\" = -B1 ] || exit 9\ncase \"$2\" in\n");
        for (path, size) in sizes {
            let _ = writeln!(
                script,
                "'{path}') printf '%s\\n' 'Filesystem 1B-blocks Used Available Use% Mounted on' \
                 '/dev/x {size} 1 2 1% {path}';;"
            );
        }
        script.push_str("*) exit 1;;\nesac");
        self.tool("df", &script);
    }

    /// Point `run`, and the node it starts, at this machine.
    pub(crate) fn host<'a>(&self, run: &'a mut Noos) -> &'a mut Noos {
        run.env(ENV_TEST_ROOT, self.root()).env("PATH", self.bin())
    }

    /// Point a node this test process runs at this machine.
    pub(crate) fn host_config(&self, config: &mut Config) {
        config.test_root = Some(self.root());
        config.tool_path = Some(self.bin().into_os_string());
        config.announce_timeout = Duration::from_secs(1);
    }
}

fn write_tool(dir: &Path, name: &str, script: &str) {
    fs::create_dir_all(dir).expect("a tools dir");
    let at = dir.join(name);
    fs::write(&at, format!("#!/bin/sh\n{script}\n")).expect("write a tool");
    fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).expect("make it runnable");
}

/// The CPUs this test process may run on, which a node it starts inherits.
fn allowed_cpu_list() -> Vec<u32> {
    let status = fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    let list = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .expect("a Cpus_allowed_list line")
        .trim();
    list.split(',')
        .flat_map(|part| {
            if let Some((from, to)) = part.split_once('-') {
                from.parse::<u32>().expect("a cpu")..=to.parse::<u32>().expect("a cpu")
            } else {
                let cpu = part.parse::<u32>().expect("a cpu");
                cpu..=cpu
            }
        })
        .collect()
}

/// How many CPUs this test process may run on.
pub(crate) fn allowed_cpus() -> u32 {
    u32::try_from(allowed_cpu_list().len()).expect("a CPU count")
}

/// How many cores of a [`Machine::full`] the CPUs this test process may run on are on.
fn allowed_cores() -> usize {
    let cores: std::collections::BTreeSet<u32> =
        allowed_cpu_list().into_iter().map(|cpu| cpu % 6).collect();
    cores.len()
}

/// The ticks each CPU of a [`Machine::full`] starts with in `/proc/stat`: user, nice, system,
/// idle, iowait, irq, softirq, steal, guest and `guest_nice`.
const STAT_START: [u64; 10] = [1000, 10, 500, 8000, 50, 1, 1, 0, 0, 0];

/// What `noos resources` prints without its usage: no `busy` or `free` lines, and no free
/// memory at the end of a `gpu` line. What the tests of hardware compare.
fn without_usage(shown: &str) -> String {
    use std::fmt::Write as _;
    shown
        .lines()
        .filter(|line| !line.starts_with("  busy    ") && !line.starts_with("  free    "))
        .map(|line| match line.rfind(", ") {
            Some(at) if line.starts_with("  gpu     ") && line.ends_with(" free") => &line[..at],
            _ => line,
        })
        .fold(String::new(), |mut text, line| {
            let _ = writeln!(text, "{line}");
            text
        })
}

/// The block a [`Machine::full`] node with CPU `model` prints as, without its first line,
/// with `busy`, `free` and the GPU's free memory as given.
fn full_block(model: &str, busy: &str, free: &str, gpu_free: &str) -> String {
    format!(
        "  system  linux x86_64\n\
         \x20 cpu     {model}, {} cores, {} threads\n\
         \x20 busy    {busy}\n\
         \x20 memory  31.2 GiB\n\
         \x20 free    {free}\n\
         \x20 disk    476.9 GiB at /\n\
         \x20 disk    931.5 GiB at /data\n\
         \x20 gpu     NVIDIA GeForce RTX 4090, 24.0 GiB, {gpu_free} free\n",
        allowed_cores(),
        allowed_cpus(),
    )
}

/// The block a [`Machine::full`] node with CPU `model` prints as, without its first line or
/// its usage.
fn full_lines(model: &str) -> String {
    format!(
        "  system  linux x86_64\n\
         \x20 cpu     {model}, {} cores, {} threads\n\
         \x20 memory  31.2 GiB\n\
         \x20 disk    476.9 GiB at /\n\
         \x20 disk    931.5 GiB at /data\n\
         \x20 gpu     NVIDIA GeForce RTX 4090, 24.0 GiB\n",
        allowed_cores(),
        allowed_cpus(),
    )
}

/// `taskset`, found on this test's own PATH: a node's PATH is its machine's tools, which
/// have none.
fn taskset() -> String {
    let taskset = std::env::split_paths(&std::env::var_os("PATH").expect("a PATH"))
        .map(|dir| dir.join("taskset"))
        .find(|candidate| candidate.is_file())
        .expect("taskset, from util-linux, is installed");
    taskset.to_str().expect("a UTF-8 path").to_owned()
}

/// Start the node in `run`'s directory on `machine`.
fn start_on(machine: &Machine, run: &mut Noos) {
    machine
        .host(run.reset_args().arg("start"))
        .assert()
        .success();
}

/// What `noos resources` prints for the node in `run`'s directory. It has to succeed, and
/// say nothing on stderr.
fn resources(run: &mut Noos) -> String {
    let output = run
        .reset_args()
        .arg("resources")
        .output()
        .expect("run the noos binary");

    assert!(
        output.status.success(),
        "`noos resources` failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        output.stderr.is_empty(),
        "`noos resources` said something on stderr: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

/// Run `noos resources` until what it prints, without its usage, is `expected`, failing
/// after [`WITHIN`].
fn until_resources(run: &mut Noos, expected: &str) {
    let deadline = Instant::now() + WITHIN;
    loop {
        let shown = resources(run);
        if without_usage(&shown) == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "`noos resources` still prints\n{shown}\nrather than\n{expected}",
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn outside_a_network_it_prints_only_this_nodes_block() {
    let machine = Machine::full(MODEL);
    let mut run = noos();
    start_on(&machine, &mut run);
    let id = node_id(run.config());

    let shown = without_usage(&resources(&mut run));

    assert_eq!(shown, format!("{id} (self)\n{}", full_lines(MODEL)));
}

#[test]
fn prints_this_node_first_then_every_member_by_node_id_with_an_empty_line_between() {
    use std::fmt::Write as _;
    let machines = [
        Machine::full("Self CPU"),
        Machine::full("Inviter CPU"),
        Machine::full("Other CPU"),
    ];
    let inviter = Inviter::spawn_with(|config| machines[1].host_config(config));
    let other = Inviter::spawn_with(|config| machines[2].host_config(config));
    other.join(&inviter);

    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    machines[0]
        .host(run.args(["join", &inviter.invite().to_string()]))
        .assert()
        .success();
    let this = node_id(run.config());

    let mut members = [(inviter.id(), "Inviter CPU"), (other.id(), "Other CPU")];
    members.sort_by_key(|(id, _)| id.to_string());
    let mut expected = format!("{this} (self)\n{}", full_lines("Self CPU"));
    for (id, model) in members {
        let _ = write!(expected, "\n{id}\n{}", full_lines(model));
    }

    until_resources(&mut run, &expected);
}

#[test]
fn a_member_whose_hardware_has_not_arrived_shows_unknown() {
    let machine = Machine::full(MODEL);
    let silent = SilentMember::spawn();
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network(&dir, &[silent.addr()]);
    let mut run = Noos::in_dir(&dir);
    start_on(&machine, &mut run);
    let this = node_id(run.config());

    let shown = without_usage(&resources(&mut run));

    assert_eq!(
        shown,
        format!(
            "{this} (self)\n{}\n{}\n  unknown\n",
            full_lines(MODEL),
            silent.id()
        ),
    );
}

#[test]
fn a_member_on_noos_0_1_0_shows_unknown() {
    let machine = Machine::full(MODEL);
    let old = Inviter::spawn_with(|config| config.withhold(noos_node::Shared::Hardware));
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    machine
        .host(run.args(["join", &old.invite().to_string()]))
        .assert()
        .success();
    let this = node_id(run.config());
    std::thread::sleep(Duration::from_secs(2));

    let shown = without_usage(&resources(&mut run));

    assert_eq!(
        shown,
        format!(
            "{this} (self)\n{}\n{}\n  unknown\n",
            full_lines(MODEL),
            old.id()
        ),
    );
}

#[test]
fn values_the_machine_cannot_report_show_as_unknown() {
    let machine = Machine::bare();
    let mut run = noos();
    start_on(&machine, &mut run);
    let id = node_id(run.config());

    let shown = resources(&mut run);

    assert_eq!(
        shown,
        format!(
            "{id} (self)\n  system  linux unknown\n  cpu     unknown\n  busy    unknown\n\
             \x20 memory  unknown\n  free    unknown\n"
        ),
        "no disks and no GPUs are lines of their own",
    );
}

#[test]
fn a_cpu_whose_cores_cannot_be_counted_shows_only_threads() {
    let machine = Machine::full(MODEL);
    let cpu = allowed_cpu_list()[0];
    fs::remove_file(machine.root().join(format!(
        "sys/devices/system/cpu/cpu{cpu}/topology/physical_package_id"
    )))
    .expect("remove one topology file");
    let mut run = noos();
    start_on(&machine, &mut run);

    let shown = resources(&mut run);

    assert!(
        shown.contains(&format!(
            "\n  cpu     {MODEL}, {} threads\n",
            allowed_cpus()
        )),
        "{shown}",
    );
}

#[test]
fn threads_are_the_cpus_the_node_may_run_on() {
    let machine = Machine::full(MODEL);
    let mut run = noos();
    machine.host(run.reset_args().arg("start"));
    let started = run
        .output_under(&[&taskset(), "-c", "0"])
        .expect("run noos start under taskset");
    assert!(started.status.success(), "{started:?}");

    let shown = resources(&mut run);

    assert!(
        shown.contains(&format!("\n  cpu     {MODEL}, 1 cores, 1 threads\n")),
        "cores count only the CPUs the node may run on: {shown}",
    );
}

/// The issue's steps: a node in a container limited to CPUs 0 and 1 and 2 GB of memory,
/// as Docker's `--cpuset-cpus 0-1 --memory 2g` sets it up on cgroup v2.
#[test]
fn a_node_in_a_container_shows_its_cpu_and_memory_limits() {
    let machine = Machine::full(MODEL);
    machine.file("/proc/self/cgroup", "0::/system.slice/docker-1234.scope\n");
    machine.file(
        "/sys/fs/cgroup/system.slice/docker-1234.scope/memory.max",
        "2147483648\n",
    );
    machine.file(
        "/sys/fs/cgroup/system.slice/docker-1234.scope/cpu.max",
        "max 100000\n",
    );
    machine.file("/sys/fs/cgroup/system.slice/memory.max", "max\n");
    let mut run = noos();
    machine.host(run.reset_args().arg("start"));
    let started = run
        .output_under(&[&taskset(), "-c", "0-1"])
        .expect("run noos start under taskset");
    assert!(started.status.success(), "{started:?}");
    let id = node_id(run.config());

    let shown = without_usage(&resources(&mut run));

    assert_eq!(
        shown,
        format!(
            "{id} (self)\n\
             \x20 system  linux x86_64\n\
             \x20 cpu     {MODEL}, 2 cores, 2 threads\n\
             \x20 memory  2.0 GiB\n\
             \x20 disk    476.9 GiB at /\n\
             \x20 disk    931.5 GiB at /data\n\
             \x20 gpu     NVIDIA GeForce RTX 4090, 24.0 GiB\n",
        ),
    );
}

/// A cgroup v1 node: its quota of CPU time limits its threads, rounded up to a whole CPU,
/// and the smallest memory limit on the way up to the root limits its memory.
#[test]
fn a_node_in_a_cgroup_v1_shows_its_quota_and_memory_limit() {
    let machine = Machine::full(MODEL);
    machine.file(
        "/proc/self/cgroup",
        "12:memory:/docker/1234\n4:cpu,cpuacct:/docker/1234\n",
    );
    machine.file(
        "/sys/fs/cgroup/memory/docker/1234/memory.limit_in_bytes",
        "9223372036854771712\n",
    );
    machine.file(
        "/sys/fs/cgroup/memory/docker/memory.limit_in_bytes",
        "1610612736\n",
    );
    machine.file("/sys/fs/cgroup/cpu/docker/1234/cpu.cfs_quota_us", "50000\n");
    machine.file(
        "/sys/fs/cgroup/cpu/docker/1234/cpu.cfs_period_us",
        "100000\n",
    );
    let mut run = noos();
    start_on(&machine, &mut run);

    let shown = resources(&mut run);

    assert!(
        shown.contains(&format!("\n  cpu     {MODEL}, 1 cores, 1 threads\n")),
        "{shown}",
    );
    assert!(shown.contains("\n  memory  1.5 GiB\n"), "{shown}");
}

/// A cgroup whose files say nothing a node can read limits nothing: the node shows what its
/// machine has.
#[test]
fn cgroup_limits_that_cannot_be_read_are_skipped() {
    let machine = Machine::full(MODEL);
    machine.file("/proc/self/cgroup", "0::/a/b\n");
    machine.file("/sys/fs/cgroup/a/b/memory.max", "lots\n");
    machine.file("/sys/fs/cgroup/a/b/cpu.max", "some 100000\n");
    let mut run = noos();
    start_on(&machine, &mut run);
    let id = node_id(run.config());

    let shown = without_usage(&resources(&mut run));

    assert_eq!(shown, format!("{id} (self)\n{}", full_lines(MODEL)));
}

#[test]
fn arm64_is_shown_as_aarch64() {
    let machine = Machine::full(MODEL);
    machine.tool("uname", "echo arm64");
    let mut run = noos();
    start_on(&machine, &mut run);

    let shown = resources(&mut run);

    assert!(shown.contains("\n  system  linux aarch64\n"), "{shown}");
}

#[test]
fn disks_are_one_per_device_at_its_shortest_path_in_byte_order() {
    let machine = Machine::full(MODEL);
    machine.file(
        "/proc/self/mountinfo",
        "30 22 8:1 / /data rw - ext4 /dev/sda1 rw\n\
         31 22 8:1 / /data/twice rw - ext4 /dev/sda1 rw\n\
         32 1 259:2 / / rw - ext4 /dev/nvme0n1p2 rw\n\
         33 22 8:17 / /a\\040b rw - ext4 /dev/sdb1 rw\n\
         34 22 7:3 / /snap/x ro - squashfs /dev/loop3 ro\n\
         35 22 8:33 / /gone rw - ext4 /dev/sdc1 rw\n",
    );
    for dir in ["/data/twice", "/a b", "/snap/x"] {
        machine.dir_at(dir);
    }
    machine.df(&[
        ("/", 1024),
        ("/data", 5 << 30),
        ("/data/twice", 5 << 30),
        ("/a b", 1536 << 20),
        ("/snap/x", 1 << 20),
        ("/gone", 1 << 20),
    ]);
    let mut run = noos();
    start_on(&machine, &mut run);

    let shown = resources(&mut run);

    let disks: Vec<&str> = shown
        .lines()
        .filter(|line| line.starts_with("  disk"))
        .collect();
    assert_eq!(
        disks,
        [
            "  disk    1.0 KiB at /",
            "  disk    1.5 GiB at /a b",
            "  disk    5.0 GiB at /data",
        ],
    );
}

#[test]
fn a_gpu_whose_memory_is_not_a_number_shows_unknown_memory() {
    let machine = Machine::full(MODEL);
    machine.tool(
        "nvidia-smi",
        "printf '%s\\n' 'NVIDIA GeForce RTX 4090, 24564' 'Tesla, Odd, [N/A]'",
    );
    let mut run = noos();
    start_on(&machine, &mut run);

    let shown = without_usage(&resources(&mut run));

    let gpus: Vec<&str> = shown
        .lines()
        .filter(|line| line.starts_with("  gpu"))
        .collect();
    assert_eq!(
        gpus,
        [
            "  gpu     NVIDIA GeForce RTX 4090, 24.0 GiB",
            "  gpu     Tesla, Odd, unknown",
        ],
    );
}

#[test]
fn tools_are_the_ones_found_first_in_the_nodes_path_when_it_starts() {
    let machine = Machine::full(MODEL);
    let first = machine.dir.path().join("first");
    write_tool(&first, "uname", "echo aarch64");
    let path = std::env::join_paths([&first, &machine.bin()]).expect("a PATH");
    let mut run = noos();
    machine
        .host(run.reset_args().arg("start"))
        .env("PATH", path);
    run.assert().success();

    let shown = resources(&mut run);

    assert!(shown.contains("\n  system  linux aarch64\n"), "{shown}");
}

#[test]
fn it_reports_the_hardware_the_node_had_when_it_started() {
    let machine = Machine::full(MODEL);
    let mut run = noos();
    start_on(&machine, &mut run);
    let id = node_id(run.config());

    machine.file("/proc/meminfo", "MemTotal: 1024 kB\n");
    machine.tool("uname", "echo aarch64");
    machine.tool("nvidia-smi", "exit 1");

    let shown = without_usage(&resources(&mut run));

    assert_eq!(shown, format!("{id} (self)\n{}", full_lines(MODEL)));
}

#[test]
fn with_no_node_running_it_says_so_and_starts_none() {
    let mut run = noos();
    run.arg("resources")
        .assert()
        .code(1)
        .stdout("")
        .stderr("noos: the node is not running\n");

    std::thread::sleep(Duration::from_millis(500));
    assert!(!node_running(run.config()), "no node answers");
    assert!(
        !run.config().data_dir.exists(),
        "nothing was made in the data directory, so no node started there",
    );
}

#[test]
fn it_takes_no_arguments() {
    noos()
        .args(["resources", "extra"])
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicates::str::contains(
            "unexpected argument 'extra' found",
        ))
        .stderr(predicates::str::contains("Usage: noos resources"));
}

#[test]
fn help_lists_it_between_ping_and_start() {
    let output = noos().arg("--help").output().expect("run noos --help");
    let help = String::from_utf8(output.stdout).expect("UTF-8 help");

    let names: Vec<String> = help_section(&help, "Commands:")
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let at = |name: &str| names.iter().position(|n| n == name).expect(name);
    // `remove` comes between them in the alphabet, and so do `run` and `services`.
    assert!(at("resources") > at("ping"), "{help}");
    assert!(at("start") > at("resources"), "{help}");
    assert!(
        help.lines()
            .any(|line| line == "  resources    Show the hardware of every node in this network"),
        "{help}",
    );

    let output = noos()
        .args(["resources", "--help"])
        .output()
        .expect("run noos resources --help");
    let help = String::from_utf8(output.stdout).expect("UTF-8 help");
    assert!(
        help.starts_with(
            "Show the hardware of every node in this network.\n\n\
             Lists this node and every member, each with its system, CPU, memory, disks and \
             GPUs. A member whose hardware this node hasn't received shows unknown. It never \
             starts a node.\n"
        ),
        "{help}",
    );
}

#[test]
fn sizes_use_binary_units_with_one_decimal_and_halves_rounded_up() {
    let cases: &[(u64, &str)] = &[
        (0, "0 B"),
        (1, "1 B"),
        (1023, "1023 B"),
        (1024, "1.0 KiB"),
        (1075, "1.0 KiB"),
        (1076, "1.1 KiB"),
        (1280, "1.3 KiB"),
        (1536, "1.5 KiB"),
        ((1 << 20) - 1, "1024.0 KiB"),
        (1 << 20, "1.0 MiB"),
        (33_520_132_096, "31.2 GiB"),
        (1 << 40, "1.0 TiB"),
        (2_000_398_934_016, "1.8 TiB"),
        (5 << 50, "5120.0 TiB"),
        (u64::MAX, "16777216.0 TiB"),
    ];

    for (bytes, expected) in cases {
        assert_eq!(format_size(*bytes), *expected, "{bytes} bytes");
    }
}

/// A node ID's full form is what a block starts with: 64 hex characters, as `noos net`
/// prints it.
#[test]
fn a_block_starts_with_the_full_node_id() {
    let machine = Machine::bare();
    let mut run = noos();
    start_on(&machine, &mut run);
    let id: NodeId = node_id(run.config());

    let shown = resources(&mut run);
    let first = shown.lines().next().expect("a first line");

    assert_eq!(first, format!("{id} (self)"));
    assert_eq!(id.to_string().len(), 64);
}

/// A tool that takes long doesn't hold up the node: `noos start` returns well within the
/// time it waits for a node, the node answers other commands at once, and `noos resources`
/// shows the whole machine, slow tool's GPU included, once the tool is done.
#[test]
fn a_slow_tool_does_not_hold_up_noos_start() {
    let machine = Machine::full(MODEL);
    // The node's PATH is the machine's tools alone, so `sleep` is named by its path.
    machine.tool(
        "nvidia-smi",
        "/bin/sleep 8\necho 'NVIDIA GeForce RTX 4090, 24564'",
    );
    let mut run = noos();

    let started = Instant::now();
    start_on(&machine, &mut run);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "`noos start` took {:?}",
        started.elapsed(),
    );
    let id = node_id(run.config());

    let asked = Instant::now();
    run.reset_args()
        .arg("status")
        .assert()
        .success()
        .stdout("running\n");
    run.reset_args().arg("net").assert().success();
    assert!(
        asked.elapsed() < Duration::from_secs(4),
        "the node took {:?} to answer while its tool ran",
        asked.elapsed(),
    );

    assert_eq!(
        without_usage(&resources(&mut run)),
        format!("{id} (self)\n{}", full_lines(MODEL)),
    );
}

/// How long a node may take to first measure its usage, 10 seconds after it starts, and a
/// little for the command.
pub(crate) const MEASURED_WITHIN: Duration = Duration::from_secs(13);

/// How long a member's usage may take to show on another node: its first measurement, 15
/// seconds for it to arrive, and a little for the command.
pub(crate) const MEMBER_WITHIN: Duration = Duration::from_secs(28);

/// Run `noos resources` until `settled` holds for what it prints, failing after `within`.
pub(crate) fn until_shown(
    run: &mut Noos,
    within: Duration,
    what: &str,
    settled: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + within;
    loop {
        let shown = resources(run);
        if settled(&shown) {
            return shown;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: `noos resources` still prints\n{shown}",
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Until it first measures, 10 seconds after it starts, a node knows none of its usage.
#[test]
fn usage_is_unknown_until_the_node_first_measures() {
    let machine = Machine::full(MODEL);
    let mut run = noos();
    start_on(&machine, &mut run);
    let id = node_id(run.config());

    let shown = resources(&mut run);

    assert_eq!(
        shown,
        format!(
            "{id} (self)\n{}",
            full_block(MODEL, "unknown", "unknown", "unknown")
        ),
    );
}

/// A `busy` line follows `cpu` and a `free` line follows `memory`: busy is the share of the
/// ticks of the node's CPUs in `/proc/stat` that were used over the last 10 seconds, free
/// is `MemAvailable`, and each GPU ends with its free memory, all read inside the test root.
#[test]
fn busy_follows_cpu_and_free_follows_memory_once_the_node_has_measured() {
    let machine = Machine::full(MODEL);
    let mut run = noos();
    start_on(&machine, &mut run);
    let id = node_id(run.config());

    // A quarter of each CPU's ticks used, iowait counted as idle.
    machine.stat(|_| [200, 0, 50, 650, 100, 0, 0, 0, 0, 0]);

    let expected = format!(
        "{id} (self)\n{}",
        full_block(MODEL, "25%", "19.5 GiB", "22.5 GiB")
    );
    until_shown(&mut run, MEASURED_WITHIN, "the node measured", |shown| {
        shown == expected
    });
}

/// Under a cgroup v2 quota and memory limit, as Docker's `--cpus 0.5 --memory 2g` sets them
/// up, busy is the cgroup's usage over the quota's CPU time, and free what the limit leaves.
#[test]
fn a_node_in_a_cgroup_shows_busy_of_its_quota_and_free_under_its_limit() {
    let machine = Machine::full(MODEL);
    let scope = "/sys/fs/cgroup/system.slice/docker-1234.scope";
    machine.file("/proc/self/cgroup", "0::/system.slice/docker-1234.scope\n");
    machine.file(&format!("{scope}/memory.max"), "2147483648\n");
    machine.file(&format!("{scope}/memory.current"), "1610612736\n");
    machine.file(&format!("{scope}/cpu.max"), "50000 100000\n");
    machine.file(&format!("{scope}/cpu.stat"), "usage_usec 1000000\n");
    let mut run = noos();
    start_on(&machine, &mut run);

    // 2.5 seconds of the 5 that half a CPU has in 10.
    machine.file(&format!("{scope}/cpu.stat"), "usage_usec 3500000\n");

    until_shown(&mut run, MEASURED_WITHIN, "the node measured", |shown| {
        shown.contains(&format!(
            "\n  cpu     {MODEL}, 1 cores, 1 threads\n  busy    50%\n"
        )) && shown.contains("\n  memory  2.0 GiB\n  free    512.0 MiB\n")
    });
}

#[test]
fn a_gpu_whose_free_memory_is_not_a_number_shows_unknown_free() {
    let machine = Machine::full(MODEL);
    machine.nvidia_smi(&[
        ("NVIDIA GeForce RTX 4090", "24564", "[N/A]"),
        ("Tesla T4", "15360", "1024"),
    ]);
    let mut run = noos();
    start_on(&machine, &mut run);

    until_shown(&mut run, MEASURED_WITHIN, "the node measured", |shown| {
        let gpus: Vec<&str> = shown
            .lines()
            .filter(|line| line.starts_with("  gpu"))
            .collect();
        gpus == [
            "  gpu     NVIDIA GeForce RTX 4090, 24.0 GiB, unknown free",
            "  gpu     Tesla T4, 15.0 GiB, 1.0 GiB free",
        ]
    });
}

/// A member's usage reaches this node, which shows it in the member's block.
#[test]
fn a_members_usage_is_shown_in_its_block() {
    let machines = [Machine::full("Self CPU"), Machine::full("Inviter CPU")];
    let inviter = Inviter::spawn_with(|config| machines[1].host_config(config));
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    machines[0]
        .host(run.args(["join", &inviter.invite().to_string()]))
        .assert()
        .success();

    // The inviter's ticks don't move, so its busy is unknown: no time passed on its CPUs.
    let expected = format!(
        "\n{}\n{}",
        inviter.id(),
        full_block("Inviter CPU", "unknown", "19.5 GiB", "22.5 GiB")
    );
    until_shown(
        &mut run,
        MEMBER_WITHIN,
        "the inviter's usage arrived",
        |shown| shown.ends_with(&expected),
    );
}

/// A member on noos 0.1.11 or earlier gives no usage: its hardware shows as before, with
/// busy and free unknown, and it still joins, lists and pings.
#[test]
fn a_member_on_noos_0_1_11_shows_its_hardware_with_unknown_usage() {
    let machines = [Machine::full("Self CPU"), Machine::full("Old CPU")];
    let old = Inviter::spawn_with(|config| {
        machines[1].host_config(config);
        config.withhold(noos_node::Shared::Usage);
    });
    let dir = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut run = Noos::in_dir(&dir);
    machines[0]
        .host(run.args(["join", &old.invite().to_string()]))
        .assert()
        .success();
    let this = node_id(run.config());

    let expected = format!(
        "{this} (self)\n{}\n{}\n{}",
        full_block("Self CPU", "unknown", "19.5 GiB", "22.5 GiB"),
        old.id(),
        full_block("Old CPU", "unknown", "unknown", "unknown"),
    );
    // Once this node has measured, it has had the time to hear from the old one twice over.
    until_shown(&mut run, MEMBER_WITHIN, "this node measured", |shown| {
        shown.contains("\n  free    19.5 GiB\n") && shown.contains("Old CPU")
    });
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(resources(&mut run), expected);

    let net = run.reset_args().arg("net").output().expect("run noos net");
    assert!(net.status.success(), "{net:?}");
    assert!(
        String::from_utf8_lossy(&net.stdout).contains(&old.id().to_string()),
        "{net:?}"
    );
    run.reset_args()
        .args(["ping", &old.id().to_string()])
        .assert()
        .success();
}
