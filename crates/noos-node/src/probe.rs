//! Reading the machine a node runs on: what [`Hardware`] it has, and, with a [`Meter`], how
//! much of it is in use ([`Usage`]).
//!
//! A node reads its machine once, as it starts, and this is how. Where a value comes from:
//!
//! | Value   | Linux                                                       | macOS                                     |
//! |---------|-------------------------------------------------------------|-------------------------------------------|
//! | arch    | `uname -m`, with `arm64` as `aarch64`, others unknown       | `sysctl -n hw.optional.arm64`             |
//! | cpu     | `/proc/cpuinfo` or `lscpu`, `/sys` topology, CPU affinity,  | `sysctl -n machdep.cpu.brand_string` etc. |
//! |         | cgroup CPU quotas                                           |                                           |
//! | memory  | `MemTotal` in `/proc/meminfo`, cgroup memory limits         | `sysctl -n hw.memsize`                    |
//! | disks   | `/proc/self/mountinfo`, then `df -B1`                       | `mount`, then `df -k`                     |
//! | gpus    | `nvidia-smi`                                                | `system_profiler SPDisplaysDataType`      |
//!
//! On Linux a node shows what it may use, not what the host has: a container or another
//! cgroup (a Linux group of processes the kernel holds to limits) caps its memory and its
//! threads (see [`Cgroups`]), and its cores are only those of the CPUs it may run on.
//!
//! On Windows a node reads nothing yet: its os is `windows`, and every other value is one
//! the machine cannot report, its usage included. Not even its arch, because an x64 build also runs, emulated,
//! on an ARM64 PC, so the build's own architecture is not the machine's.
//!
//! Every tool is the one found first on the search path when the [`Probe`] is made, which
//! is when the node starts: a tool that moves afterwards is not looked for again. Tools run
//! with no input, with their error output thrown away and `LC_ALL=C`, so what they print
//! is in the words this module reads. A tool that is missing, fails, runs too long or
//! prints something this cannot read is a value the machine cannot report.
//!
//! With a test root ([`Config::test_root`](crate::Config::test_root)), every file under
//! `/proc` and `/sys` named above or by [`Meter`] is read at the same path inside it, and a Linux mount
//! path is checked for being a directory there too. `df` is still asked about the mount
//! path itself, never the one inside the root. The CPUs this process may run on are the
//! one thing read from the real `/proc` regardless, because they are this process's own.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::{
    process::Command,
    time::{Instant, timeout_at},
};

use crate::{Cpu, Disk, Gpu, GpuMemory, Hardware, Usage};

/// How long one tool may run before its answer is given up on.
///
/// Generous, because a node reads its machine once and `system_profiler` can take a few
/// seconds; bounded, because a wedged `nvidia-smi` must not keep a node from ever saying
/// what it has. A node reads its machine in the background, so a slow tool never holds up
/// its start.
const TOOL_LIMIT: Duration = Duration::from_secs(10);

/// The longest reading a machine can take: at most two rounds of tools, one after the
/// other (a mount table, then every `df` at once), each round within [`TOOL_LIMIT`].
pub(crate) const PROBE_LIMIT: Duration = Duration::from_secs(2 * TOOL_LIMIT.as_secs());

/// The tools a probe may run, looked up once when it is made.
const TOOLS: &[&str] = &[
    "uname",
    "lscpu",
    "nvidia-smi",
    "sysctl",
    "system_profiler",
    "mount",
    "df",
    "vm_stat",
];

/// The operating systems a node reads hardware on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Os {
    Linux,
    Macos,
    Windows,
}

impl Os {
    /// The system this build of noos runs on.
    pub(crate) fn host() -> Os {
        if cfg!(target_os = "macos") {
            Os::Macos
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
    }

    /// How `noos resources` names it.
    fn name(self) -> &'static str {
        match self {
            Os::Linux => "linux",
            Os::Macos => "macos",
            Os::Windows => "windows",
        }
    }
}

/// How to read one machine: which system it is, where its system files are, and which
/// tool each name runs.
#[derive(Debug, Clone)]
pub(crate) struct Probe {
    os: Os,
    /// The directory system files are read inside, or `None` for `/`.
    root: Option<PathBuf>,
    /// Each tool found on the search path, by name, as the path that was found.
    tools: BTreeMap<&'static str, PathBuf>,
    /// The CPUs this process could run on when the probe was made, on Linux, each once and
    /// in order.
    affinity: Option<Vec<u32>>,
}

impl Probe {
    /// A probe for `os`, reading system files inside `root` when it is set, and running the
    /// tools found first in `path`, or in this process's `PATH` when it is `None`.
    ///
    /// The tools are looked up here, once.
    pub(crate) fn new(os: Os, root: Option<PathBuf>, path: Option<OsString>) -> Probe {
        let path = path
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        let dirs: Vec<PathBuf> = std::env::split_paths(&path)
            // An empty entry means the working directory, which is no place to look for the
            // tools a daemon runs.
            .filter(|dir| dir.is_absolute())
            .collect();

        let tools = TOOLS
            .iter()
            .filter_map(|name| {
                dirs.iter()
                    .map(|dir| dir.join(name))
                    .find(|candidate| is_executable(candidate))
                    .map(|found| (*name, found))
            })
            .collect();

        let affinity = match os {
            Os::Linux => allowed_cpus(),
            Os::Macos | Os::Windows => None,
        };

        Probe {
            os,
            root,
            tools,
            affinity,
        }
    }

    /// The same probe, taking `affinity` as the CPUs this process may run on, so a test of
    /// a Linux machine doesn't depend on the system the test runs on.
    #[cfg(all(test, unix))]
    fn with_affinity(mut self, affinity: Option<Vec<u32>>) -> Probe {
        self.affinity = affinity;
        self
    }

    /// Read the machine.
    pub(crate) async fn hardware(&self) -> Hardware {
        match self.os {
            Os::Linux => self.linux().await,
            Os::Macos => self.macos().await,
            Os::Windows => Hardware {
                os: Os::Windows.name().to_owned(),
                arch: None,
                cpu: None,
                memory: None,
                disks: Vec::new(),
                gpus: Vec::new(),
            },
        }
    }

    async fn linux(&self) -> Hardware {
        let cgroups = self.cgroups();
        let (arch, cpu, gpus, disks) = tokio::join!(
            self.linux_arch(),
            self.linux_cpu(&cgroups),
            self.linux_gpus(),
            self.linux_disks(),
        );
        let memory = self
            .file("/proc/meminfo")
            .as_deref()
            .and_then(meminfo_total)
            .map(|total| match self.memory_limit(&cgroups) {
                Some(limit) => total.min(limit),
                None => total,
            });

        Hardware {
            os: Os::Linux.name().to_owned(),
            arch,
            cpu,
            memory,
            disks,
            gpus,
        }
    }

    async fn macos(&self) -> Hardware {
        let (arm64, model, cores, threads, memory, gpus, disks) = tokio::join!(
            self.sysctl("hw.optional.arm64"),
            self.sysctl("machdep.cpu.brand_string"),
            self.sysctl("hw.physicalcpu"),
            self.sysctl("hw.logicalcpu"),
            self.sysctl("hw.memsize"),
            self.macos_gpus(),
            self.macos_disks(),
        );

        let arch = if arm64.as_deref() == Some("1") {
            "aarch64"
        } else {
            "x86_64"
        };
        let cpu = match (model, threads.as_deref().and_then(parse_u32)) {
            (Some(model), Some(threads)) => Some(Cpu {
                model,
                cores: cores.as_deref().and_then(parse_u32),
                threads,
            }),
            _ => None,
        };

        Hardware {
            os: Os::Macos.name().to_owned(),
            arch: Some(arch.to_owned()),
            cpu,
            memory: memory.as_deref().and_then(|text| text.parse().ok()),
            disks,
            gpus,
        }
    }

    async fn linux_arch(&self) -> Option<String> {
        // Only the two architectures noos builds for are shown; anything else is unknown.
        match trimmed(self.run("uname", &["-m"]).await?)?.as_str() {
            "x86_64" => Some("x86_64".to_owned()),
            "aarch64" | "arm64" => Some("aarch64".to_owned()),
            _ => None,
        }
    }

    async fn linux_cpu(&self, cgroups: &Cgroups) -> Option<Cpu> {
        let model = match self
            .file("/proc/cpuinfo")
            .as_deref()
            .and_then(cpuinfo_model)
        {
            Some(model) => model,
            None => lscpu_model(&self.run("lscpu", &[]).await?)?,
        };
        let affinity = self.affinity.as_ref()?;
        let mut threads = u32::try_from(affinity.len()).ok()?;
        if let Some(quota) = self.cpu_quota(cgroups) {
            threads = threads.min(u32::try_from(quota).unwrap_or(u32::MAX));
        }

        Some(Cpu {
            model,
            cores: self.linux_cores(affinity).map(|cores| cores.min(threads)),
            threads,
        })
    }

    /// Distinct pairs of package and core among the CPUs in `affinity`, or `None` when any
    /// of them lacks either.
    fn linux_cores(&self, affinity: &[u32]) -> Option<u32> {
        let mut cores = BTreeSet::new();
        for &cpu in affinity {
            let topology = format!("/sys/devices/system/cpu/cpu{cpu}/topology");
            let package = trimmed(self.file(&format!("{topology}/physical_package_id"))?)?;
            let core = trimmed(self.file(&format!("{topology}/core_id"))?)?;
            cores.insert((package, core));
        }

        u32::try_from(cores.len()).ok()
    }

    /// This process's cgroups, as `/proc/self/cgroup` names them, or none when it can't be
    /// read.
    fn cgroups(&self) -> Cgroups {
        self.file("/proc/self/cgroup")
            .as_deref()
            .map(Cgroups::parse)
            .unwrap_or_default()
    }

    /// The smallest memory limit, in bytes, of `cgroups` and the cgroups above them, or
    /// `None` when none sets one that can be read.
    fn memory_limit(&self, cgroups: &Cgroups) -> Option<u64> {
        let v2 = up_to_root(V2_ROOT, cgroups.unified.as_deref())
            .into_iter()
            .filter_map(|dir| {
                let text = trimmed(self.file(&format!("{dir}/memory.max"))?)?;
                text.parse::<u64>().ok()
            });
        let v1 = up_to_root(V1_MEMORY_ROOT, cgroups.memory.as_deref())
            .into_iter()
            .filter_map(|dir| {
                let text = trimmed(self.file(&format!("{dir}/memory.limit_in_bytes"))?)?;
                text.parse::<u64>().ok()
            });

        v2.chain(v1).min()
    }

    /// The smallest CPU quota of `cgroups` and the cgroups above them, in whole CPUs rounded
    /// up, or `None` when none sets one that can be read.
    fn cpu_quota(&self, cgroups: &Cgroups) -> Option<u64> {
        self.quotas(cgroups)
            .iter()
            .map(|quota| quota.quota.div_ceil(quota.period))
            .min()
    }

    /// Every CPU quota that can be read of `cgroups` and the cgroups above them: cgroup v2's,
    /// from the node's own cgroup up, then cgroup v1's.
    fn quotas(&self, cgroups: &Cgroups) -> Vec<Quota> {
        let v2 = up_to_root(V2_ROOT, cgroups.unified.as_deref())
            .into_iter()
            .filter_map(|dir| {
                let text = self.file(&format!("{dir}/cpu.max"))?;
                let mut fields = text.split_whitespace();
                let (quota, period) = (fields.next()?, fields.next()?);
                if fields.next().is_some() {
                    return None;
                }
                Quota::new(dir, false, quota.parse().ok()?, period.parse().ok()?)
            });
        let v1 = up_to_root(V1_CPU_ROOT, cgroups.cpu.as_deref())
            .into_iter()
            .filter_map(|dir| {
                let quota = self.file(&format!("{dir}/cpu.cfs_quota_us"))?;
                let period = self.file(&format!("{dir}/cpu.cfs_period_us"))?;
                Quota::new(
                    dir,
                    true,
                    quota.trim().parse().ok()?,
                    period.trim().parse().ok()?,
                )
            });

        v2.chain(v1).collect()
    }

    /// The CPU time this node has used and had so far, as [`busy`] compares two of them, or
    /// `None` when it can't be read.
    fn cpu_times(&self) -> Option<CpuTimes> {
        match self.os {
            Os::Linux => self.linux_cpu_times(),
            Os::Macos => macos_cpu_times(),
            Os::Windows => None,
        }
    }

    /// Under a CPU quota, the usage of the cgroup that sets the smallest one, which is the
    /// quota the node runs up against; otherwise the ticks of each CPU in its affinity.
    fn linux_cpu_times(&self) -> Option<CpuTimes> {
        let cgroups = self.cgroups();
        let smallest = self.quotas(&cgroups).into_iter().reduce(|smallest, quota| {
            let (a, b) = (&smallest, &quota);
            let below = u128::from(b.quota) * u128::from(a.period)
                < u128::from(a.quota) * u128::from(b.period);
            if below { quota } else { smallest }
        });

        if let Some(quota) = smallest {
            let used_ns = if quota.v1 {
                let text = self.file(&format!("{}/cpuacct.usage", quota.dir))?;
                text.trim().parse::<u64>().ok()?
            } else {
                let text = self.file(&format!("{}/cpu.stat", quota.dir))?;
                let usec = text.lines().find_map(|line| {
                    let (key, value) = line.split_once(' ')?;
                    (key == "usage_usec").then(|| value.trim().parse::<u64>().ok())?
                })?;
                usec.checked_mul(1000)?
            };
            return Some(CpuTimes::Cgroup {
                used_ns,
                quota: quota.quota,
                period: quota.period,
            });
        }

        let affinity = self.affinity.as_ref()?;
        let all = proc_stat_ticks(&self.file("/proc/stat")?)?;
        let mine: BTreeMap<u32, Ticks> = affinity
            .iter()
            .filter_map(|cpu| all.get(cpu).map(|ticks| (*cpu, *ticks)))
            .collect();

        (!mine.is_empty()).then_some(CpuTimes::Cpus(mine))
    }

    /// The memory available to new work, in bytes: on Linux, `MemAvailable` or what the
    /// tightest cgroup memory limit leaves, whichever is smaller.
    async fn free(&self) -> Option<u64> {
        match self.os {
            Os::Linux => self.linux_free(),
            Os::Macos => {
                let printed = self.run_within("vm_stat", &[], USAGE_TOOL_LIMIT).await?;
                vm_stat_free(&printed)
            }
            Os::Windows => None,
        }
    }

    fn linux_free(&self) -> Option<u64> {
        let available = meminfo_bytes(&self.file("/proc/meminfo")?, "MemAvailable")?;
        let cgroups = self.cgroups();
        let left = |dir: &str, limit: &str, usage: &str| {
            let limit = trimmed(self.file(&format!("{dir}/{limit}"))?)?;
            let usage = trimmed(self.file(&format!("{dir}/{usage}"))?)?;
            Some(
                limit
                    .parse::<u64>()
                    .ok()?
                    .saturating_sub(usage.parse().ok()?),
            )
        };

        let v2 = up_to_root(V2_ROOT, cgroups.unified.as_deref())
            .into_iter()
            .filter_map(|dir| left(&dir, "memory.max", "memory.current"));
        let v1 = up_to_root(V1_MEMORY_ROOT, cgroups.memory.as_deref())
            .into_iter()
            .filter_map(|dir| left(&dir, "memory.limit_in_bytes", "memory.usage_in_bytes"));

        Some(v2.chain(v1).fold(available, u64::min))
    }

    /// The free memory of each GPU `nvidia-smi` lists, on Linux; none elsewhere.
    async fn gpu_free(&self) -> Vec<Option<u64>> {
        if self.os != Os::Linux {
            return Vec::new();
        }
        let printed = self
            .run_within(
                "nvidia-smi",
                &[
                    "--query-gpu=name,memory.total,memory.free",
                    "--format=csv,noheader,nounits",
                ],
                USAGE_TOOL_LIMIT,
            )
            .await;

        printed.as_deref().map(nvidia_free).unwrap_or_default()
    }

    async fn linux_gpus(&self) -> Vec<Gpu> {
        let printed = self
            .run(
                "nvidia-smi",
                &[
                    "--query-gpu=name,memory.total",
                    "--format=csv,noheader,nounits",
                ],
            )
            .await;

        printed.as_deref().map(nvidia_gpus).unwrap_or_default()
    }

    async fn linux_disks(&self) -> Vec<Disk> {
        let Some(table) = self.file("/proc/self/mountinfo") else {
            return Vec::new();
        };

        let mounts = mountinfo_devices(&table)
            .into_iter()
            .filter(|(_, path)| self.inside(path).is_dir());

        self.sized(shortest_per_device(mounts), "-B1", 1).await
    }

    async fn macos_gpus(&self) -> Vec<Gpu> {
        let printed = self.run("system_profiler", &["SPDisplaysDataType"]).await;

        printed.as_deref().map(display_adapters).unwrap_or_default()
    }

    async fn macos_disks(&self) -> Vec<Disk> {
        let Some(table) = self.run("mount", &[]).await else {
            return Vec::new();
        };

        let mounts = mount_table(&table).into_iter().filter(|(_, path)| {
            path == "/"
                || path
                    .strip_prefix("/Volumes/")
                    .is_some_and(|name| !name.is_empty() && !name.contains('/'))
        });

        self.sized(shortest_per_device(mounts), "-k", 1024).await
    }

    /// Each of `paths` with the size `df <flag>` reports for it, times `unit`, ordered by
    /// path. A path whose size cannot be read is left out.
    ///
    /// Every `df` runs at once, so a slow disk costs one [`TOOL_LIMIT`] rather than one
    /// per disk.
    async fn sized(&self, paths: Vec<String>, flag: &str, unit: u64) -> Vec<Disk> {
        let calls: Vec<Vec<&str>> = paths.iter().map(|path| vec![flag, path.as_str()]).collect();
        let printed_all = self.run_all("df", &calls).await;

        let mut disks = Vec::new();
        for (path, printed) in paths.iter().zip(printed_all) {
            let Some(printed) = printed else {
                continue;
            };
            let Some(size) = df_size(&printed).and_then(|size| size.checked_mul(unit)) else {
                continue;
            };
            disks.push(Disk {
                path: path.trim().to_owned(),
                size,
            });
        }

        disks.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
        disks
    }

    /// What `sysctl -n <key>` prints, trimmed, or `None`.
    async fn sysctl(&self, key: &str) -> Option<String> {
        trimmed(self.run("sysctl", &["-n", key]).await?)
    }

    /// The system file `path`, read inside the test root when there is one.
    fn file(&self, path: &str) -> Option<String> {
        let bytes = std::fs::read(self.inside(path)).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Where `path` is for this probe: inside the test root, or itself.
    fn inside(&self, path: &str) -> PathBuf {
        match &self.root {
            Some(root) => root.join(path.trim_start_matches('/')),
            None => PathBuf::from(path),
        }
    }

    /// Run the tool `name` with `args`, and what it printed when it succeeded.
    async fn run(&self, name: &str, args: &[&str]) -> Option<String> {
        self.run_within(name, args, TOOL_LIMIT).await
    }

    /// [`run`](Self::run), allowing it `limit`.
    async fn run_within(&self, name: &str, args: &[&str], limit: Duration) -> Option<String> {
        self.run_all_within(name, &[args.to_vec()], limit)
            .await
            .pop()
            .flatten()
    }

    /// Run the tool `name` once with each of `calls`, all at once, and what each printed
    /// when it succeeded, in the same order. All of them share one [`TOOL_LIMIT`].
    async fn run_all(&self, name: &str, calls: &[Vec<&str>]) -> Vec<Option<String>> {
        self.run_all_within(name, calls, TOOL_LIMIT).await
    }

    /// [`run_all`](Self::run_all), allowing them `limit`.
    async fn run_all_within(
        &self,
        name: &str,
        calls: &[Vec<&str>],
        limit: Duration,
    ) -> Vec<Option<String>> {
        let Some(program) = self.tools.get(name) else {
            return vec![None; calls.len()];
        };

        let deadline = Instant::now() + limit;
        // Every child starts before any is waited on, so they run side by side.
        let children: Vec<_> = calls.iter().map(|args| spawn(program, args)).collect();

        let mut printed = Vec::with_capacity(children.len());
        for child in children {
            let output = match child {
                Some(child) => timeout_at(deadline, child.wait_with_output()).await,
                None => {
                    printed.push(None);
                    continue;
                }
            };
            printed.push(match output {
                Ok(Ok(output)) if output.status.success() => {
                    Some(String::from_utf8_lossy(&output.stdout).into_owned())
                }
                _ => None,
            });
        }

        printed
    }
}

/// What measures a machine's [`Usage`], which a node does every 10 seconds.
///
/// How busy a machine is, is a share of the CPU time that passed between two measurements,
/// so a meter keeps the CPU times of the last one, starting with those of when it was made.
///
/// | Value    | Linux                                                       | macOS                       |
/// |----------|-------------------------------------------------------------|-----------------------------|
/// | busy     | `/proc/stat` for the CPUs in the affinity, or under a CPU   | `host_statistics`' CPU load |
/// |          | quota the cgroup's `cpu.stat` or `cpuacct.usage`            | ticks                       |
/// | free     | `MemAvailable` in `/proc/meminfo`, less under each cgroup   | `vm_stat`                   |
/// |          | memory limit what its usage leaves                          |                             |
/// | GPU free | `nvidia-smi`                                                | none                        |
///
/// On Linux, a CPU's used ticks are `user`, `nice`, `system`, `irq`, `softirq` and `steal`,
/// and its idle ones `idle` and `iowait`: waiting on a disk leaves the CPU free for other
/// work, while time stolen by the hypervisor is time the node could not have. `guest` and
/// `guest_nice` are already counted in `user` and `nice`. A share is rounded to the nearest
/// whole percent, a half up.
#[derive(Debug)]
pub(crate) struct Meter {
    probe: Probe,
    /// When the last measurement was, or when this meter started.
    since: Instant,
    /// The CPU times as of [`since`](Self::since), or `None` when they could not be read.
    last: Option<(Instant, CpuTimes)>,
}

impl Meter {
    /// A meter for the machine `probe` reads, starting now.
    pub(crate) fn start(probe: Probe) -> Meter {
        Meter::start_at(probe, Instant::now())
    }

    /// A meter for the machine `probe` reads, starting `at`.
    pub(crate) fn start_at(probe: Probe, at: Instant) -> Meter {
        let last = probe.cpu_times().map(|times| (at, times));
        Meter {
            probe,
            since: at,
            last,
        }
    }

    /// When the last measurement was, or when this meter started: what the next one measures
    /// how busy the machine was since.
    pub(crate) fn since(&self) -> Instant {
        self.since
    }

    /// Measure the machine now.
    pub(crate) async fn measure(&mut self) -> Usage {
        self.measure_at(Instant::now()).await
    }

    /// Measure the machine, as of `at`: busy over the time since the last measurement.
    pub(crate) async fn measure_at(&mut self, at: Instant) -> Usage {
        let now = self.probe.cpu_times();
        let busy = match (&self.last, &now) {
            (Some((then, before)), Some(after)) => {
                busy(before, after, at.saturating_duration_since(*then))
            }
            _ => None,
        };
        self.last = now.map(|times| (at, times));
        self.since = at;

        let (free, gpus) = tokio::join!(self.probe.free(), self.probe.gpu_free());
        Usage { busy, free, gpus }
    }
}

/// How long a tool run to measure usage may take: well inside the 10 seconds between two
/// measurements.
const USAGE_TOOL_LIMIT: Duration = Duration::from_secs(5);

/// A CPU's used and total ticks.
type Ticks = (u64, u64);

/// The CPU time a machine has used and had, as of one measurement.
#[derive(Debug, Clone)]
enum CpuTimes {
    /// The ticks of each CPU the node may run on, from `/proc/stat`.
    Cpus(BTreeMap<u32, Ticks>),
    /// The CPU time used by the cgroup that sets the smallest quota, in nanoseconds, and that
    /// quota, as CPU time per period.
    Cgroup {
        used_ns: u64,
        quota: u64,
        period: u64,
    },
    /// The host's ticks as macOS counts them, which wrap: user, system, idle and nice.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Host([u32; 4]),
}

/// The share of CPU time used between `before` and `after`, `elapsed` apart, as a whole
/// percent, or `None` when they can't be compared or no time passed.
fn busy(before: &CpuTimes, after: &CpuTimes, elapsed: Duration) -> Option<u8> {
    match (before, after) {
        (CpuTimes::Cpus(before), CpuTimes::Cpus(after)) => {
            let (mut used, mut total) = (0u128, 0u128);
            for (cpu, (used_after, total_after)) in after {
                let Some((used_before, total_before)) = before.get(cpu) else {
                    continue;
                };
                // A CPU whose ticks went back, as one taken offline and back may, is skipped.
                let (Some(more_used), Some(more_total)) = (
                    used_after.checked_sub(*used_before),
                    total_after.checked_sub(*total_before),
                ) else {
                    continue;
                };
                used += u128::from(more_used);
                total += u128::from(more_total);
            }
            percent(used, total)
        }
        (
            CpuTimes::Cgroup {
                used_ns: before, ..
            },
            CpuTimes::Cgroup {
                used_ns: after,
                quota,
                period,
            },
        ) => {
            // Used over what the quota gives in `elapsed`: elapsed * quota / period.
            let used = u128::from(after.checked_sub(*before)?);
            percent(
                used * u128::from(*period),
                elapsed.as_nanos() * u128::from(*quota),
            )
        }
        (CpuTimes::Host(before), CpuTimes::Host(after)) => {
            let more: Vec<u128> = after
                .iter()
                .zip(before)
                .map(|(after, before)| u128::from(after.wrapping_sub(*before)))
                .collect();
            let (user, system, idle, nice) = (more[0], more[1], more[2], more[3]);
            percent(user + system + nice, user + system + idle + nice)
        }
        _ => None,
    }
}

/// `part` of `whole` as a whole percent, a half rounded up, and at most 100; `None` for
/// nothing of nothing.
fn percent(part: u128, whole: u128) -> Option<u8> {
    if whole == 0 {
        return None;
    }
    let rounded = (part.saturating_mul(200).saturating_add(whole)) / whole.saturating_mul(2);
    u8::try_from(rounded.min(100)).ok()
}

/// The used and total ticks of each CPU in a `/proc/stat`, by its number, or `None` when a
/// CPU's line can't be read.
fn proc_stat_ticks(text: &str) -> Option<BTreeMap<u32, Ticks>> {
    let mut cpus = BTreeMap::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(number) = fields.next().and_then(|name| name.strip_prefix("cpu")) else {
            continue;
        };
        // `cpu` alone is every CPU's ticks summed.
        if number.is_empty() {
            continue;
        }
        let cpu: u32 = number.parse().ok()?;
        let ticks: Vec<u64> = fields
            .map(|field| field.parse().ok())
            .collect::<Option<_>>()?;
        if ticks.len() < 4 {
            return None;
        }
        let tick = |at: usize| ticks.get(at).copied().unwrap_or(0);
        // user, nice, system, irq, softirq and steal; then idle and iowait.
        let used = [0, 1, 2, 5, 6, 7]
            .into_iter()
            .fold(0u64, |sum, at| sum.saturating_add(tick(at)));
        let idle = tick(3).saturating_add(tick(4));
        cpus.insert(cpu, (used, used.saturating_add(idle)));
    }

    Some(cpus)
}

/// The host's CPU ticks, on macOS.
#[cfg(target_os = "macos")]
// Mach's `host_statistics`, which std doesn't wrap.
#[allow(unsafe_code)]
fn macos_cpu_times() -> Option<CpuTimes> {
    use std::sync::OnceLock;

    unsafe extern "C" {
        fn mach_host_self() -> u32;
        fn host_statistics(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    }
    /// `HOST_CPU_LOAD_INFO`, whose answer is `CPU_STATE_MAX` (4) tick counts.
    const HOST_CPU_LOAD_INFO: i32 = 3;
    const CPU_STATE_MAX: u32 = 4;

    // Each call to `mach_host_self` takes another reference to the port, so it is asked once.
    static HOST: OnceLock<u32> = OnceLock::new();
    // SAFETY: it takes nothing, and returns the host's port.
    let host = *HOST.get_or_init(|| unsafe { mach_host_self() });

    let mut ticks = [0u32; CPU_STATE_MAX as usize];
    let mut count = CPU_STATE_MAX;
    // SAFETY: `ticks` holds `count` integers, which is what this flavor writes.
    let status = unsafe {
        host_statistics(
            host,
            HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &mut count,
        )
    };

    (status == 0 && count == CPU_STATE_MAX).then_some(CpuTimes::Host(ticks))
}

/// Off macOS, a probe of a Mac can't read its CPU ticks: they are only the host's own.
#[cfg(not(target_os = "macos"))]
fn macos_cpu_times() -> Option<CpuTimes> {
    None
}

/// One CPU quota of a cgroup: `quota` of CPU time per `period`.
#[derive(Debug)]
struct Quota {
    /// The cgroup's directory.
    dir: String,
    /// Whether it is a cgroup v1 one.
    v1: bool,
    quota: u64,
    period: u64,
}

impl Quota {
    /// A quota as a cgroup sets it, or `None` when it sets none (a negative one, as cgroup
    /// v1's `-1`) or can't be one.
    fn new(dir: String, v1: bool, quota: i64, period: i64) -> Option<Quota> {
        let (quota, period) = (u64::try_from(quota).ok()?, u64::try_from(period).ok()?);
        if quota == 0 || period == 0 {
            return None;
        }
        Some(Quota {
            dir,
            v1,
            quota,
            period,
        })
    }
}

/// Start `program`, retrying a moment later when it is busy being written: a tool written
/// just before it runs, as a test does, can still be open for writing in a process that was
/// forked at that instant.
fn spawn(program: &Path, args: &[&str]) -> Option<tokio::process::Child> {
    for _ in 0..50 {
        let started = Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();

        match started {
            Ok(child) => return Some(child),
            Err(err) if err.kind() == io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }

    None
}

/// Whether `path` is a file this user may run.
#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// On Windows, where no tool is run yet, any file.
#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// `text` with its whitespace trimmed, or `None` when nothing is left.
fn trimmed(text: String) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn parse_u32(text: &str) -> Option<u32> {
    text.trim().parse().ok()
}

/// The value of the first line of `text` whose key, before a `:`, is `key`.
fn first_value(text: &str, key: &str) -> Option<String> {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim() == key)
        .and_then(|(_, value)| trimmed(value.to_owned()))
}

/// The first `model name` in a `/proc/cpuinfo`.
fn cpuinfo_model(text: &str) -> Option<String> {
    first_value(text, "model name")
}

/// The first `Model name` that `lscpu` prints.
fn lscpu_model(text: &str) -> Option<String> {
    first_value(text, "Model name")
}

/// The CPUs a list such as `0-3,6` names, or `None` when it is not one.
fn cpu_list(text: &str) -> Option<Vec<u32>> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }

    let mut cpus = Vec::new();
    for part in text.split(',') {
        match part.split_once('-') {
            Some((from, to)) => {
                let (from, to) = (parse_u32(from)?, parse_u32(to)?);
                if from > to {
                    return None;
                }
                cpus.extend(from..=to);
            }
            None => cpus.push(parse_u32(part)?),
        }
    }

    Some(cpus)
}

/// The CPUs this process may run on, its CPU affinity, each once and in order.
fn allowed_cpus() -> Option<Vec<u32>> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let list = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?;
    let cpus: BTreeSet<u32> = cpu_list(list)?.into_iter().collect();

    (!cpus.is_empty()).then(|| cpus.into_iter().collect())
}

/// Where cgroup v2 is mounted.
const V2_ROOT: &str = "/sys/fs/cgroup";
/// Where cgroup v1's `memory` hierarchy is mounted.
const V1_MEMORY_ROOT: &str = "/sys/fs/cgroup/memory";
/// Where cgroup v1's `cpu` hierarchy is mounted.
const V1_CPU_ROOT: &str = "/sys/fs/cgroup/cpu";

/// The cgroups this process is in, by the paths `/proc/self/cgroup` names, each relative to
/// its hierarchy's root.
///
/// For example, in a Docker container on cgroup v1, a line `11:memory:/docker/abc` puts the
/// process's memory limits in `/sys/fs/cgroup/memory/docker/abc`, and in the directories
/// above it, up to `/sys/fs/cgroup/memory`. On cgroup v2 there is one hierarchy, and its
/// line is `0::/docker/abc`.
#[derive(Debug, Default)]
struct Cgroups {
    /// The cgroup v2 path, from the line `0::<path>`.
    unified: Option<String>,
    /// The cgroup v1 path of the hierarchy whose controllers include `memory`.
    memory: Option<String>,
    /// The cgroup v1 path of the hierarchy whose controllers include `cpu`.
    cpu: Option<String>,
}

impl Cgroups {
    fn parse(text: &str) -> Cgroups {
        let mut cgroups = Cgroups::default();
        for line in text.lines() {
            let mut fields = line.splitn(3, ':');
            let (Some(id), Some(controllers), Some(path)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let path = path.trim().to_owned();
            if id == "0" && controllers.is_empty() {
                cgroups.unified = Some(path);
                continue;
            }
            let has = |name: &str| controllers.split(',').any(|controller| controller == name);
            if has("memory") {
                cgroups.memory = Some(path.clone());
            }
            if has("cpu") {
                cgroups.cpu = Some(path);
            }
        }
        cgroups
    }
}

/// The directory of the cgroup at `path` under `root`, then each directory above it up to
/// `root` itself; none when there is no `path`, or it isn't a plain absolute path.
fn up_to_root(root: &str, path: Option<&str>) -> Vec<String> {
    let Some(path) = path.and_then(|path| path.strip_prefix('/')) else {
        return Vec::new();
    };
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.iter().any(|part| *part == "." || *part == "..") {
        return Vec::new();
    }

    (0..=parts.len())
        .rev()
        .map(|depth| {
            parts[..depth]
                .iter()
                .fold(root.to_owned(), |dir, part| format!("{dir}/{part}"))
        })
        .collect()
}

/// `MemTotal` from a `/proc/meminfo`, in bytes.
fn meminfo_total(text: &str) -> Option<u64> {
    meminfo_bytes(text, "MemTotal")
}

/// The value of `key` in a `/proc/meminfo`, in bytes.
fn meminfo_bytes(text: &str, key: &str) -> Option<u64> {
    let value = first_value(text, key)?;
    let kib = value.strip_suffix("kB").unwrap_or(&value).trim();

    kib.parse::<u64>().ok()?.checked_mul(1024)
}

/// The free, inactive and speculative pages in what `vm_stat` prints, in bytes.
fn vm_stat_free(text: &str) -> Option<u64> {
    let size: u64 = text
        .split_once("page size of ")?
        .1
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = |key: &str| -> Option<u64> {
        first_value(text, key)?
            .strip_suffix('.')?
            .trim()
            .parse()
            .ok()
    };

    pages("Pages free")?
        .checked_add(pages("Pages inactive")?)?
        .checked_add(pages("Pages speculative")?)?
        .checked_mul(size)
}

/// The free memory of each GPU in what `nvidia-smi
/// --query-gpu=name,memory.total,memory.free` prints as CSV, in MiB: the same GPUs as
/// [`nvidia_gpus`] reads from its query without `memory.free`.
fn nvidia_free(text: &str) -> Vec<Option<u64>> {
    text.lines()
        .filter_map(|line| {
            let (rest, free) = line.rsplit_once(',')?;
            let (name, _total) = rest.rsplit_once(',')?;
            trimmed(name.to_owned())?;
            Some(
                free.trim()
                    .parse::<u64>()
                    .ok()
                    .and_then(|mib| mib.checked_mul(1 << 20)),
            )
        })
        .collect()
}

/// The mounts of block devices in a `/proc/self/mountinfo`, as their `major:minor` and
/// their decoded mount path.
fn mountinfo_devices(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let device = *fields.get(2)?;
            let path = decode(fields.get(4)?);
            // Optional fields come next, as many as there are, and a lone `-` ends them.
            let separator = fields.iter().skip(6).position(|field| *field == "-")? + 6;
            let source = decode(fields.get(separator + 2)?);

            let block = source.starts_with("/dev/") && !source.starts_with("/dev/loop");
            block.then(|| (device.to_owned(), path))
        })
        .collect()
}

/// A path from the mount table with its escapes, such as `\040` for a space, decoded.
fn decode(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());

    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes.get(i + 1..i + 4).filter(|digits| {
            bytes[i] == b'\\' && digits.iter().all(|digit| (b'0'..=b'7').contains(digit))
        });
        match octal.and_then(|digits| u8::from_str_radix(std::str::from_utf8(digits).ok()?, 8).ok())
        {
            Some(byte) => {
                decoded.push(byte);
                i += 4;
            }
            None => {
                decoded.push(bytes[i]);
                i += 1;
            }
        }
    }

    String::from_utf8_lossy(&decoded).into_owned()
}

/// One path per device, out of `(device, path)` mounts: the one with the fewest bytes, and
/// of those the first in byte order.
fn shortest_per_device(mounts: impl Iterator<Item = (String, String)>) -> Vec<String> {
    let mut shortest: BTreeMap<String, String> = BTreeMap::new();

    for (device, path) in mounts {
        let better = match shortest.get(&device) {
            Some(kept) => (path.len(), path.as_bytes()) < (kept.len(), kept.as_bytes()),
            None => true,
        };
        if better {
            shortest.insert(device, path);
        }
    }

    shortest.into_values().collect()
}

/// The mounts in what macOS's `mount` prints, as their source and their mount path: the
/// text before the first ` on `, and the text after it up to the last ` (`.
fn mount_table(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (source, rest) = line.split_once(" on ")?;
            let (path, _options) = rest.rsplit_once(" (")?;
            Some((source.to_owned(), path.to_owned()))
        })
        .collect()
}

/// The size column of what `df` prints for one path: the first number after the
/// filesystem's name.
fn df_size(text: &str) -> Option<u64> {
    let mut lines = text.lines();
    let _header = lines.next()?;
    let rest: Vec<&str> = lines.flat_map(str::split_whitespace).collect();

    rest.iter()
        .skip(1)
        .find(|token| token.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|token| token.parse().ok())
}

/// The GPUs in what `nvidia-smi --query-gpu=name,memory.total` prints as CSV, in MiB.
fn nvidia_gpus(text: &str) -> Vec<Gpu> {
    text.lines()
        .filter_map(|line| {
            let (name, memory) = line.rsplit_once(',')?;
            let name = trimmed(name.to_owned())?;
            let memory = match memory.trim().parse::<u64>() {
                Ok(mib) => mib
                    .checked_mul(1 << 20)
                    .map_or(GpuMemory::Unknown, GpuMemory::Bytes),
                Err(_) => GpuMemory::Unknown,
            };
            Some(Gpu { name, memory })
        })
        .collect()
}

/// The display adapters in what `system_profiler SPDisplaysDataType` prints that have a
/// `Chipset Model`, in its order.
///
/// An adapter is a section one level below `Graphics/Displays:`, and its own values are
/// the lines one level below that, which leaves out its `Displays:` subsection.
fn display_adapters(text: &str) -> Vec<Gpu> {
    let lines: Vec<(usize, &str)> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| (line.len() - line.trim_start().len(), line.trim()))
        .collect();

    let Some(start) = lines
        .iter()
        .position(|(_, line)| *line == "Graphics/Displays:")
    else {
        return Vec::new();
    };
    let top = lines[start].0;
    let section: Vec<(usize, &str)> = lines[start + 1..]
        .iter()
        .copied()
        .take_while(|(indent, _)| *indent > top)
        .collect();
    let Some(adapter_indent) = section.iter().map(|(indent, _)| *indent).min() else {
        return Vec::new();
    };

    let mut gpus = Vec::new();
    let mut i = 0;
    while i < section.len() {
        if section[i].0 != adapter_indent {
            i += 1;
            continue;
        }
        let body: Vec<(usize, &str)> = section[i + 1..]
            .iter()
            .copied()
            .take_while(|(indent, _)| *indent > adapter_indent)
            .collect();
        i += 1 + body.len();

        let Some(value_indent) = body.iter().map(|(indent, _)| *indent).min() else {
            continue;
        };
        let values: Vec<(&str, &str)> = body
            .iter()
            .filter(|(indent, _)| *indent == value_indent)
            .filter_map(|(_, line)| line.split_once(':'))
            .map(|(key, value)| (key.trim(), value.trim()))
            .collect();
        let value = |key: &str| {
            values
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| *value)
        };

        let Some(name) = value("Chipset Model").filter(|name| !name.is_empty()) else {
            continue;
        };
        let memory = value("VRAM (Total)")
            .and_then(vram_bytes)
            .map_or(GpuMemory::Shared, GpuMemory::Bytes);
        gpus.push(Gpu {
            name: name.to_owned(),
            memory,
        });
    }

    gpus
}

/// A `VRAM (Total)` such as `4 GB` in bytes: a whole number of MB or GB.
fn vram_bytes(text: &str) -> Option<u64> {
    let (count, unit) = text.split_once(' ')?;
    if count.is_empty() || !count.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let count: u64 = count.parse().ok()?;
    let unit = match unit {
        "MB" => 1 << 20,
        "GB" => 1 << 30,
        _ => return None,
    };

    count.checked_mul(unit)
}

#[cfg(test)]
mod windows_tests {
    use super::*;

    #[tokio::test]
    async fn a_windows_machine_reports_its_os_and_nothing_else() {
        let tools = tempfile::tempdir().expect("an empty tools dir");
        let probe = Probe::new(Os::Windows, None, Some(tools.path().into()));

        assert_eq!(
            probe.hardware().await,
            Hardware {
                os: "windows".to_owned(),
                arch: None,
                cpu: None,
                memory: None,
                disks: Vec::new(),
                gpus: Vec::new(),
            },
        );
    }

    #[tokio::test]
    async fn a_windows_machine_measures_no_usage() {
        let tools = tempfile::tempdir().expect("an empty tools dir");
        let probe = Probe::new(Os::Windows, None, Some(tools.path().into()));
        let start = Instant::now();
        let mut meter = Meter::start_at(probe, start);

        let usage = meter.measure_at(start + Duration::from_secs(10)).await;

        assert_eq!(usage, Usage::default());
    }
}

/// The CPU load macOS reports can't be faked, so on a Mac this measures the real one, and
/// checks only its form.
#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;

    #[tokio::test]
    async fn macos_busy_is_a_whole_percent_from_0_to_100() {
        let tools = tempfile::tempdir().expect("an empty tools dir");
        let probe = Probe::new(Os::Macos, None, Some(tools.path().into()));
        let start = Instant::now();
        let mut meter = Meter::start_at(probe, start);
        tokio::time::sleep(Duration::from_secs(1)).await;

        let busy = meter.measure_at(Instant::now()).await.busy;

        assert!(busy.is_some_and(|busy| busy <= 100), "busy: {busy:?}");
    }
}

// The stand-in tools are shell scripts.
#[cfg(all(test, unix))]
mod tests {
    //! Each test builds a machine: system files inside a test root, and stand-ins for the
    //! tools a node runs, as shell scripts in a directory of their own that is the whole
    //! search path. A tool a test does not write is a tool the machine does not have.

    use std::{fs, os::unix::fs::PermissionsExt, path::Path};

    use tempfile::TempDir;

    use super::*;
    use crate::{Cpu, Disk, Gpu, GpuMemory};

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;

    /// A machine for one test: a test root and a directory of tools.
    struct Machine {
        dir: TempDir,
    }

    impl Machine {
        fn new() -> Machine {
            let dir = tempfile::tempdir().expect("a temp dir for a machine");
            fs::create_dir_all(dir.path().join("root")).expect("a test root");
            fs::create_dir_all(dir.path().join("bin")).expect("a tools dir");
            Machine { dir }
        }

        fn root(&self) -> PathBuf {
            self.dir.path().join("root")
        }

        fn bin(&self) -> PathBuf {
            self.dir.path().join("bin")
        }

        /// Write the system file `path` (absolute, as the node names it) inside the root.
        fn file(&self, path: &str, contents: &str) {
            let at = self.inside(path);
            fs::create_dir_all(at.parent().expect("a parent")).expect("the file's directory");
            fs::write(at, contents).expect("write a system file");
        }

        /// Make `path` a directory inside the root.
        fn dir_at(&self, path: &str) {
            fs::create_dir_all(self.inside(path)).expect("a directory in the root");
        }

        fn inside(&self, path: &str) -> PathBuf {
            self.root().join(path.trim_start_matches('/'))
        }

        /// A tool named `name` that runs `script` with `/bin/sh`.
        fn tool(&self, name: &str, script: &str) {
            let at = self.bin().join(name);
            fs::write(&at, format!("#!/bin/sh\n{script}\n")).expect("write a tool");
            fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).expect("make it runnable");
        }

        /// A file in this machine's directory, outside the root, for a tool to write to.
        fn log(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        async fn hardware(&self, os: Os) -> Hardware {
            self.hardware_on(os, (0..THREADS).collect()).await
        }

        /// The hardware of this machine, for a process that may run on the CPUs `affinity`.
        async fn hardware_on(&self, os: Os, affinity: Vec<u32>) -> Hardware {
            Probe::new(os, Some(self.root()), Some(self.bin().into_os_string()))
                .with_affinity(Some(affinity))
                .hardware()
                .await
        }
    }

    /// How many CPUs a test machine's process may run on: CPUs 0 to 3.
    const THREADS: u32 = 4;

    /// How many CPUs this test process may run on, which is what a node started from it
    /// counts as its threads.
    #[cfg(target_os = "linux")]
    fn process_affinity() -> u32 {
        let status = fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
        let list = status
            .lines()
            .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
            .expect("a Cpus_allowed_list line")
            .trim();
        list.split(',')
            .map(|part| match part.split_once('-') {
                Some((from, to)) => {
                    to.parse::<u32>().expect("a cpu") - from.parse::<u32>().expect("a cpu") + 1
                }
                None => 1,
            })
            .sum()
    }

    /// A tool that prints `lines` and exits 0.
    fn prints(lines: &[&str]) -> String {
        let mut script = String::from("printf '%s\\n'");
        for line in lines {
            script.push_str(&format!(" '{}'", line.replace('\'', "'\\''")));
        }
        script
    }

    // --- system -------------------------------------------------------------------------

    #[tokio::test]
    async fn linux_system_is_linux_and_what_uname_m_prints() {
        let machine = Machine::new();
        machine.tool("uname", "[ \"$*\" = -m ] || exit 9\necho x86_64");

        let hardware = machine.hardware(Os::Linux).await;

        assert_eq!(hardware.os, "linux");
        assert_eq!(hardware.arch.as_deref(), Some("x86_64"));
    }

    #[tokio::test]
    async fn linux_arm64_is_shown_as_aarch64() {
        for printed in ["arm64", "aarch64"] {
            let machine = Machine::new();
            machine.tool("uname", &format!("echo {printed}"));

            let hardware = machine.hardware(Os::Linux).await;

            assert_eq!(
                hardware.arch.as_deref(),
                Some("aarch64"),
                "uname -m: {printed}"
            );
        }
    }

    #[tokio::test]
    async fn linux_arch_is_unknown_when_uname_cannot_say() {
        let missing = Machine::new();
        assert_eq!(missing.hardware(Os::Linux).await.arch, None, "no uname");

        let failing = Machine::new();
        failing.tool("uname", "echo x86_64\nexit 1");
        assert_eq!(failing.hardware(Os::Linux).await.arch, None, "uname fails");

        let silent = Machine::new();
        silent.tool("uname", "echo '  '");
        assert_eq!(
            silent.hardware(Os::Linux).await.arch,
            None,
            "uname prints nothing"
        );
    }

    #[tokio::test]
    async fn linux_arch_other_than_x86_64_or_aarch64_is_unknown() {
        for printed in ["i686", "armv7l", "riscv64", "x86_64 extra"] {
            let machine = Machine::new();
            machine.tool("uname", &format!("echo '{printed}'"));
            assert_eq!(
                machine.hardware(Os::Linux).await.arch,
                None,
                "uname -m: {printed}"
            );
        }
    }

    #[tokio::test]
    async fn macos_arch_is_aarch64_when_hw_optional_arm64_is_1() {
        let machine = Machine::new();
        machine.tool(
            "sysctl",
            "[ \"$1\" = -n ] || exit 9\n[ \"$2\" = hw.optional.arm64 ] && echo 1",
        );
        // Under Rosetta, uname says x86_64, and the machine is still an arm64 one.
        machine.tool("uname", "echo x86_64");

        let hardware = machine.hardware(Os::Macos).await;

        assert_eq!(hardware.os, "macos");
        assert_eq!(hardware.arch.as_deref(), Some("aarch64"));
    }

    #[tokio::test]
    async fn macos_arch_is_x86_64_otherwise() {
        let zero = Machine::new();
        zero.tool("sysctl", "[ \"$2\" = hw.optional.arm64 ] && echo 0");
        assert_eq!(
            zero.hardware(Os::Macos).await.arch.as_deref(),
            Some("x86_64")
        );

        // An Intel Mac has no such key at all, so sysctl fails on it.
        let missing = Machine::new();
        missing.tool("sysctl", "exit 1");
        assert_eq!(
            missing.hardware(Os::Macos).await.arch.as_deref(),
            Some("x86_64"),
        );
    }

    // --- cpu ----------------------------------------------------------------------------

    /// CPUs 0 to 3 online, two threads per core, and CPU 4 offline on a core of its own.
    fn two_core_topology(machine: &Machine) {
        machine.file("/sys/devices/system/cpu/online", "0-3\n");
        for (cpu, package, core) in [(0, 0, 0), (1, 0, 0), (2, 0, 1), (3, 0, 1), (4, 1, 9)] {
            let dir = format!("/sys/devices/system/cpu/cpu{cpu}/topology");
            machine.file(
                &format!("{dir}/physical_package_id"),
                &format!("{package}\n"),
            );
            machine.file(&format!("{dir}/core_id"), &format!("{core}\n"));
        }
    }

    const CPUINFO: &str = "processor\t: 0\nvendor_id\t: GenuineIntel\n\
                           model name\t: Intel(R) Core(TM) i7-8850H CPU @ 2.60GHz\n\n\
                           processor\t: 1\nmodel name\t: Some Other Model\n";

    #[tokio::test]
    async fn linux_cpu_is_the_first_model_name_with_cores_and_threads() {
        let machine = Machine::new();
        machine.file("/proc/cpuinfo", CPUINFO);
        two_core_topology(&machine);

        let hardware = machine.hardware(Os::Linux).await;

        assert_eq!(
            hardware.cpu,
            Some(Cpu {
                model: "Intel(R) Core(TM) i7-8850H CPU @ 2.60GHz".to_owned(),
                cores: Some(2),
                threads: THREADS,
            }),
        );
    }

    #[tokio::test]
    async fn linux_cores_count_distinct_package_and_core_pairs() {
        let machine = Machine::new();
        machine.file("/proc/cpuinfo", CPUINFO);
        // The process may run on CPUs 0 and 2 to 3: the same core ID in two packages is two
        // cores. CPU 1 is online, and not one this process may run on.
        machine.file("/sys/devices/system/cpu/online", "0-3\n");
        for (cpu, package, core) in [(0, 0, 0), (1, 0, 5), (2, 1, 0), (3, 1, 0)] {
            let dir = format!("/sys/devices/system/cpu/cpu{cpu}/topology");
            machine.file(
                &format!("{dir}/physical_package_id"),
                &format!("{package}\n"),
            );
            machine.file(&format!("{dir}/core_id"), &format!("{core}\n"));
        }

        let cpu = machine
            .hardware_on(Os::Linux, vec![0, 2, 3])
            .await
            .cpu
            .expect("a cpu");

        assert_eq!(cpu.cores, Some(2));
    }

    #[tokio::test]
    async fn linux_cpu_model_falls_back_to_lscpu() {
        let machine = Machine::new();
        // An arm64 cpuinfo, which names no model.
        machine.file("/proc/cpuinfo", "processor\t: 0\nBogoMIPS\t: 48.00\n");
        machine.tool(
            "lscpu",
            &prints(&[
                "Architecture:            aarch64",
                "  Model name:            Cortex-A72",
                "    Model name:          Cortex-A53",
            ]),
        );
        two_core_topology(&machine);

        let cpu = machine.hardware(Os::Linux).await.cpu.expect("a cpu");

        assert_eq!(cpu.model, "Cortex-A72");
        assert_eq!(cpu.cores, Some(2));
    }

    #[tokio::test]
    async fn linux_cpu_without_topology_has_only_threads() {
        let machine = Machine::new();
        machine.file("/proc/cpuinfo", CPUINFO);
        two_core_topology(&machine);
        fs::remove_file(
            machine
                .root()
                .join("sys/devices/system/cpu/cpu3/topology/core_id"),
        )
        .expect("remove one topology file");

        let cpu = machine.hardware(Os::Linux).await.cpu.expect("a cpu");

        assert_eq!(
            cpu.cores, None,
            "one CPU the process may run on lacks its core_id"
        );
        assert_eq!(cpu.threads, THREADS);

        let no_topology = Machine::new();
        no_topology.file("/proc/cpuinfo", CPUINFO);
        let cpu = no_topology.hardware(Os::Linux).await.cpu.expect("a cpu");
        assert_eq!(cpu.cores, None, "no topology at all");
    }

    #[tokio::test]
    async fn linux_cpu_is_unknown_without_a_model() {
        let machine = Machine::new();
        machine.file("/proc/cpuinfo", "processor\t: 0\n");
        two_core_topology(&machine);

        assert_eq!(machine.hardware(Os::Linux).await.cpu, None);
    }

    #[tokio::test]
    async fn macos_cpu_comes_from_sysctl() {
        let machine = Machine::new();
        machine.tool(
            "sysctl",
            "[ \"$1\" = -n ] || exit 9\ncase \"$2\" in\n\
             machdep.cpu.brand_string) echo 'Apple M2 Pro';;\n\
             hw.physicalcpu) echo 10;;\n\
             hw.logicalcpu) echo 12;;\n\
             *) exit 1;;\nesac",
        );

        let hardware = machine.hardware(Os::Macos).await;

        assert_eq!(
            hardware.cpu,
            Some(Cpu {
                model: "Apple M2 Pro".to_owned(),
                cores: Some(10),
                threads: 12,
            }),
        );
    }

    #[tokio::test]
    async fn macos_cpu_without_a_core_count_has_only_threads() {
        let machine = Machine::new();
        machine.tool(
            "sysctl",
            "case \"$2\" in\nmachdep.cpu.brand_string) echo 'Intel(R) Core(TM) i9';;\n\
             hw.physicalcpu) echo lots;;\nhw.logicalcpu) echo 16;;\n*) exit 1;;\nesac",
        );

        let cpu = machine.hardware(Os::Macos).await.cpu.expect("a cpu");

        assert_eq!(cpu.cores, None);
        assert_eq!(cpu.threads, 16);
    }

    #[tokio::test]
    async fn macos_cpu_is_unknown_without_a_model_or_a_thread_count() {
        let no_model = Machine::new();
        no_model.tool(
            "sysctl",
            "case \"$2\" in\nhw.physicalcpu) echo 8;;\nhw.logicalcpu) echo 8;;\n*) exit 1;;\nesac",
        );
        assert_eq!(no_model.hardware(Os::Macos).await.cpu, None, "no model");

        let no_threads = Machine::new();
        no_threads.tool(
            "sysctl",
            "case \"$2\" in\nmachdep.cpu.brand_string) echo 'Apple M1';;\n\
             hw.physicalcpu) echo 8;;\n*) exit 1;;\nesac",
        );
        assert_eq!(no_threads.hardware(Os::Macos).await.cpu, None, "no threads");
    }

    // --- memory -------------------------------------------------------------------------

    #[tokio::test]
    async fn linux_memory_is_memtotal() {
        let machine = Machine::new();
        machine.file(
            "/proc/meminfo",
            "MemTotal:       32734504 kB\nMemFree:         1000000 kB\n",
        );

        let hardware = machine.hardware(Os::Linux).await;

        assert_eq!(hardware.memory, Some(32734504 * 1024));
    }

    #[tokio::test]
    async fn linux_memory_is_unknown_without_memtotal() {
        let missing = Machine::new();
        assert_eq!(missing.hardware(Os::Linux).await.memory, None);

        let garbled = Machine::new();
        garbled.file("/proc/meminfo", "MemTotal:       lots kB\n");
        assert_eq!(garbled.hardware(Os::Linux).await.memory, None);
    }

    #[tokio::test]
    async fn macos_memory_is_hw_memsize() {
        let machine = Machine::new();
        machine.tool("sysctl", "[ \"$2\" = hw.memsize ] && echo 34359738368");

        assert_eq!(machine.hardware(Os::Macos).await.memory, Some(32 * GIB));
    }

    // --- disks --------------------------------------------------------------------------

    /// A `df -B1` that logs its arguments and knows the sizes in `sizes`.
    fn linux_df(machine: &Machine, sizes: &[(&str, u64)]) {
        let log = machine.log("df.log");
        let mut script = format!(
            "printf '%s\\n' \"$*\" >> '{}'\n[ \"$1\" = -B1 ] || exit 9\ncase \"$2\" in\n",
            log.display()
        );
        for (path, size) in sizes {
            script.push_str(&format!(
                "'{path}') printf '%s\\n' 'Filesystem     1B-blocks  Used Available Use% Mounted on' \
                 '/dev/x {size} 1 2 1% {path}';;\n"
            ));
        }
        script.push_str("*) exit 1;;\nesac");
        machine.tool("df", &script);
    }

    const MOUNTINFO: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw,errors=remount-ro
23 22 8:1 / /data rw,relatime shared:2 - ext4 /dev/sda1 rw
24 22 8:1 /sub /data/again rw,relatime shared:3 - ext4 /dev/sda1 rw
25 22 0:5 / /proc rw,nosuid - proc proc rw
26 22 7:0 / /snap/core/1 ro shared:4 - squashfs /dev/loop0 ro
27 22 8:17 / /mnt/my\\040disk rw - ext4 /dev/sdb1 rw
28 22 8:33 / /missing rw - ext4 /dev/sdc1 rw
29 22 8:49 / /bb rw - ext4 /dev/sdd1 rw
30 22 8:49 / /aa rw - ext4 /dev/sdd1 rw
31 22 0:40 / /tmp rw - tmpfs tmpfs rw
";

    fn linux_mounts(machine: &Machine) {
        machine.file("/proc/self/mountinfo", MOUNTINFO);
        for dir in [
            "/data",
            "/data/again",
            "/snap/core/1",
            "/mnt/my disk",
            "/bb",
            "/aa",
            "/tmp",
            "/proc",
        ] {
            machine.dir_at(dir);
        }
        // `/missing` is in the table and is no directory, so it is not a disk.
    }

    #[tokio::test]
    async fn linux_disks_are_block_devices_at_their_shortest_mount_path() {
        let machine = Machine::new();
        linux_mounts(&machine);
        linux_df(
            &machine,
            &[
                ("/", 512 * GIB),
                ("/data", 931 * GIB),
                ("/data/again", 931 * GIB),
                ("/mnt/my disk", 100 * GIB),
                ("/missing", 7 * GIB),
                ("/aa", 5 * GIB),
                ("/bb", 5 * GIB),
                ("/tmp", GIB),
            ],
        );

        let hardware = machine.hardware(Os::Linux).await;

        let disk = |path: &str, size| Disk {
            path: path.to_owned(),
            size,
        };
        assert_eq!(
            hardware.disks,
            [
                disk("/", 512 * GIB),
                disk("/aa", 5 * GIB),
                disk("/data", 931 * GIB),
                disk("/mnt/my disk", 100 * GIB),
            ],
        );
    }

    #[tokio::test]
    async fn linux_df_is_asked_about_the_decoded_mount_path() {
        let machine = Machine::new();
        linux_mounts(&machine);
        linux_df(&machine, &[("/", GIB), ("/mnt/my disk", GIB)]);

        machine.hardware(Os::Linux).await;

        let log = fs::read_to_string(machine.log("df.log")).expect("df ran");
        let mut asked: Vec<&str> = log.lines().collect();
        asked.sort();
        assert!(
            asked.contains(&"-B1 /mnt/my disk"),
            "df was asked: {asked:?}"
        );
        assert!(
            !log.contains(&*machine.root().to_string_lossy()),
            "df is never asked about a path inside the test root: {asked:?}",
        );
    }

    #[tokio::test]
    async fn linux_disk_whose_size_cannot_be_read_is_left_out() {
        let machine = Machine::new();
        linux_mounts(&machine);
        // Only `/` has a size: every other path makes df fail.
        linux_df(&machine, &[("/", GIB)]);

        let hardware = machine.hardware(Os::Linux).await;

        assert_eq!(
            hardware.disks,
            [Disk {
                path: "/".to_owned(),
                size: GIB,
            }],
        );
    }

    #[tokio::test]
    async fn linux_disks_are_empty_without_a_mount_table() {
        let machine = Machine::new();
        linux_df(&machine, &[("/", GIB)]);

        assert_eq!(machine.hardware(Os::Linux).await.disks, []);
    }

    /// A `df -k` that knows the sizes in `sizes`, in KiB.
    fn macos_df(machine: &Machine, sizes: &[(&str, u64)]) {
        let mut script = String::from("[ \"$1\" = -k ] || exit 9\ncase \"$2\" in\n");
        for (path, size) in sizes {
            script.push_str(&format!(
                "'{path}') printf '%s\\n' 'Filesystem   1024-blocks      Used Available Capacity iused ifree %iused  Mounted on' \
                 '/dev/disk9 {size} 10 20 1% 1 2 0% {path}';;\n"
            ));
        }
        script.push_str("*) exit 1;;\nesac");
        machine.tool("df", &script);
    }

    #[tokio::test]
    async fn macos_disks_are_root_and_the_volumes_directly_under_volumes() {
        let machine = Machine::new();
        machine.tool(
            "mount",
            &prints(&[
                "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)",
                "devfs on /dev (devfs, local, nobrowse)",
                "/dev/disk3s5 on /System/Volumes/Data (apfs, local, journaled, nobrowse)",
                "map auto_home on /System/Volumes/Data/home (autofs, automounted, nobrowse)",
                "/dev/disk7s1 on /Volumes/My (Backup) Disk (apfs, local, nodev, nosuid)",
                "/dev/disk5s1 on /Volumes/Longer Name (apfs, local)",
                "/dev/disk5s1 on /Volumes/Short (apfs, local)",
                "/dev/disk6s1 on /Volumes/Ext/Inner (hfs, local)",
            ]),
        );
        macos_df(
            &machine,
            &[
                ("/", 1000),
                ("/System/Volumes/Data", 2000),
                ("/Volumes/My (Backup) Disk", 3000),
                ("/Volumes/Longer Name", 4000),
                ("/Volumes/Short", 4000),
                ("/Volumes/Ext/Inner", 5000),
            ],
        );

        let hardware = machine.hardware(Os::Macos).await;

        let disk = |path: &str, kib: u64| Disk {
            path: path.to_owned(),
            size: kib * 1024,
        };
        assert_eq!(
            hardware.disks,
            [
                disk("/", 1000),
                disk("/Volumes/My (Backup) Disk", 3000),
                disk("/Volumes/Short", 4000),
            ],
        );
    }

    // --- gpus ---------------------------------------------------------------------------

    #[tokio::test]
    async fn linux_gpus_come_from_nvidia_smi_in_its_order() {
        let machine = Machine::new();
        machine.tool(
            "nvidia-smi",
            &format!(
                "[ \"$*\" = '--query-gpu=name,memory.total --format=csv,noheader,nounits' ] || exit 9\n{}",
                prints(&[
                    "NVIDIA GeForce RTX 4090, 24564",
                    "Odd, Name, [N/A]",
                    "Tesla T4, 15360",
                ]),
            ),
        );

        let hardware = machine.hardware(Os::Linux).await;

        assert_eq!(
            hardware.gpus,
            [
                Gpu {
                    name: "NVIDIA GeForce RTX 4090".to_owned(),
                    memory: GpuMemory::Bytes(24564 * MIB),
                },
                Gpu {
                    name: "Odd, Name".to_owned(),
                    memory: GpuMemory::Unknown,
                },
                Gpu {
                    name: "Tesla T4".to_owned(),
                    memory: GpuMemory::Bytes(15360 * MIB),
                },
            ],
        );
    }

    #[tokio::test]
    async fn linux_gpus_are_empty_without_nvidia_smi() {
        let missing = Machine::new();
        assert_eq!(missing.hardware(Os::Linux).await.gpus, []);

        let failing = Machine::new();
        failing.tool("nvidia-smi", "echo 'NVIDIA-SMI has failed'\nexit 9");
        assert_eq!(failing.hardware(Os::Linux).await.gpus, []);
    }

    const DISPLAYS: &[&str] = &[
        "Graphics/Displays:",
        "",
        "    Intel UHD Graphics 630:",
        "",
        "      Chipset Model: Intel UHD Graphics 630",
        "      Type: GPU",
        "      VRAM (Dynamic, Max): 1536 MB",
        "",
        "    Radeon Pro 560X:",
        "",
        "      Chipset Model: Radeon Pro 560X",
        "      VRAM (Total): 4 GB",
        "      Displays:",
        "        Color LCD:",
        "          Chipset Model: Not An Adapter",
        "          VRAM (Total): 9 GB",
        "",
        "    Mystery:",
        "",
        "      Type: GPU",
        "      Displays:",
        "        Projector:",
        "          Chipset Model: Not An Adapter Either",
        "",
        "    Old Card:",
        "",
        "      Chipset Model: Old Card",
        "      VRAM (Total): 512 MB",
        "",
        "    Odd Card:",
        "",
        "      Chipset Model: Odd Card",
        "      VRAM (Total): 1.5 GB",
    ];

    #[tokio::test]
    async fn macos_gpus_are_the_display_adapters_with_a_chipset_model() {
        let machine = Machine::new();
        machine.tool(
            "system_profiler",
            &format!(
                "[ \"$*\" = SPDisplaysDataType ] || exit 9\n{}",
                prints(DISPLAYS)
            ),
        );

        let hardware = machine.hardware(Os::Macos).await;

        let gpu = |name: &str, memory| Gpu {
            name: name.to_owned(),
            memory,
        };
        assert_eq!(
            hardware.gpus,
            [
                gpu("Intel UHD Graphics 630", GpuMemory::Shared),
                gpu("Radeon Pro 560X", GpuMemory::Bytes(4 * GIB)),
                gpu("Old Card", GpuMemory::Bytes(512 * MIB)),
                gpu("Odd Card", GpuMemory::Shared),
            ],
        );
    }

    // --- cgroup limits ------------------------------------------------------------------

    /// A machine with 32 GiB of memory, the CPUs of [`two_core_topology`], and the node's
    /// cgroups named by `cgroups`, as `/proc/self/cgroup` lists them.
    fn limited(cgroups: &str) -> Machine {
        let machine = Machine::new();
        machine.file("/proc/cpuinfo", CPUINFO);
        machine.file("/proc/meminfo", "MemTotal:       33554432 kB\n");
        two_core_topology(&machine);
        machine.file("/proc/self/cgroup", cgroups);
        machine
    }

    #[tokio::test]
    async fn linux_memory_is_the_smallest_cgroup_v2_memory_max_up_to_the_root() {
        let machine = limited("0::/a/b/c\n");
        machine.file("/sys/fs/cgroup/a/b/c/memory.max", "max\n");
        machine.file("/sys/fs/cgroup/a/b/memory.max", "3221225472\n");
        machine.file("/sys/fs/cgroup/a/memory.max", "2147483648\n");
        // A sibling's limit is not the node's.
        machine.file("/sys/fs/cgroup/a/other/memory.max", "1073741824\n");

        assert_eq!(machine.hardware(Os::Linux).await.memory, Some(2 * GIB));
    }

    #[tokio::test]
    async fn linux_memory_is_memtotal_when_it_is_below_every_limit() {
        let machine = limited("0::/a\n");
        machine.file("/sys/fs/cgroup/a/memory.max", &format!("{}\n", 64 * GIB));

        assert_eq!(machine.hardware(Os::Linux).await.memory, Some(32 * GIB));
    }

    #[tokio::test]
    async fn linux_memory_is_the_smallest_cgroup_v1_memory_limit_in_bytes() {
        let machine = limited("12:cpu,cpuacct:/x\n11:memory:/docker/abc\n");
        // What cgroup v1 shows for no limit: a number above any machine's memory.
        machine.file(
            "/sys/fs/cgroup/memory/docker/abc/memory.limit_in_bytes",
            "9223372036854771712\n",
        );
        machine.file(
            "/sys/fs/cgroup/memory/docker/memory.limit_in_bytes",
            "1073741824\n",
        );
        // The cpu hierarchy holds no memory limit of the node's.
        machine.file("/sys/fs/cgroup/cpu/x/memory.limit_in_bytes", "1048576\n");

        assert_eq!(machine.hardware(Os::Linux).await.memory, Some(GIB));
    }

    #[tokio::test]
    async fn linux_memory_limits_that_cannot_be_read_are_skipped() {
        let garbled = limited("0::/a/b\n");
        garbled.file("/sys/fs/cgroup/a/b/memory.max", "lots\n");
        garbled.file("/sys/fs/cgroup/a/memory.max", "\n");
        assert_eq!(
            garbled.hardware(Os::Linux).await.memory,
            Some(32 * GIB),
            "unparseable limits",
        );

        let partly = limited("0::/a/b\n");
        partly.file("/sys/fs/cgroup/a/b/memory.max", "lots\n");
        partly.file("/sys/fs/cgroup/a/memory.max", "1073741824\n");
        assert_eq!(
            partly.hardware(Os::Linux).await.memory,
            Some(GIB),
            "an unparseable limit leaves the others",
        );

        let unnamed = Machine::new();
        unnamed.file("/proc/meminfo", "MemTotal:       33554432 kB\n");
        unnamed.file("/sys/fs/cgroup/memory.max", "1073741824\n");
        assert_eq!(
            unnamed.hardware(Os::Linux).await.memory,
            Some(32 * GIB),
            "no /proc/self/cgroup",
        );
    }

    #[tokio::test]
    async fn linux_memory_is_unknown_without_memtotal_even_with_a_limit() {
        let machine = Machine::new();
        machine.file("/proc/self/cgroup", "0::/a\n");
        machine.file("/sys/fs/cgroup/a/memory.max", "1073741824\n");

        assert_eq!(machine.hardware(Os::Linux).await.memory, None);
    }

    #[tokio::test]
    async fn linux_threads_are_the_smallest_cgroup_v2_cpu_max_rounded_up() {
        let machine = limited("0::/a/b/c\n");
        machine.file("/sys/fs/cgroup/a/b/c/cpu.max", "max 100000\n");
        machine.file("/sys/fs/cgroup/a/b/cpu.max", "150000 100000\n");
        machine.file("/sys/fs/cgroup/a/cpu.max", "300000 100000\n");

        let cpu = machine.hardware(Os::Linux).await.cpu.expect("a cpu");

        assert_eq!(cpu.threads, 2, "1.5 CPUs round up to 2");
        assert_eq!(cpu.cores, Some(2));
    }

    #[tokio::test]
    async fn linux_threads_are_the_smallest_cgroup_v1_cfs_quota_rounded_up() {
        let machine = limited("5:cpuset:/s\n4:cpu,cpuacct:/k/j\n");
        machine.file("/sys/fs/cgroup/cpu/k/j/cpu.cfs_quota_us", "-1\n");
        machine.file("/sys/fs/cgroup/cpu/k/j/cpu.cfs_period_us", "100000\n");
        machine.file("/sys/fs/cgroup/cpu/k/cpu.cfs_quota_us", "250000\n");
        machine.file("/sys/fs/cgroup/cpu/k/cpu.cfs_period_us", "100000\n");
        // `cpuset` is not `cpu`: its hierarchy holds no quota of the node's.
        machine.file("/sys/fs/cgroup/cpu/s/cpu.cfs_quota_us", "100000\n");
        machine.file("/sys/fs/cgroup/cpu/s/cpu.cfs_period_us", "100000\n");

        let cpu = machine.hardware(Os::Linux).await.cpu.expect("a cpu");

        assert_eq!(cpu.threads, 3);
    }

    #[tokio::test]
    async fn linux_threads_are_the_affinity_when_it_is_below_every_quota() {
        let machine = limited("0::/a\n");
        machine.file("/sys/fs/cgroup/a/cpu.max", "800000 100000\n");

        let cpu = machine.hardware(Os::Linux).await.cpu.expect("a cpu");

        assert_eq!(cpu.threads, THREADS);
    }

    #[tokio::test]
    async fn linux_cpu_quotas_that_cannot_be_read_are_skipped() {
        for (file, contents) in [
            ("cpu.max", "lots 100000\n"),
            ("cpu.max", "100000 0\n"),
            ("cpu.max", "100000\n"),
            ("cpu.max", "\n"),
        ] {
            let machine = limited("0::/a\n");
            machine.file(&format!("/sys/fs/cgroup/a/{file}"), contents);
            let cpu = machine.hardware(Os::Linux).await.cpu.expect("a cpu");
            assert_eq!(cpu.threads, THREADS, "{file}: {contents:?}");
        }

        let no_period = limited("4:cpu:/k\n");
        no_period.file("/sys/fs/cgroup/cpu/k/cpu.cfs_quota_us", "100000\n");
        let cpu = no_period.hardware(Os::Linux).await.cpu.expect("a cpu");
        assert_eq!(cpu.threads, THREADS, "a quota without a period");
    }

    #[tokio::test]
    async fn linux_cores_are_never_more_than_threads() {
        let machine = limited("0::/a\n");
        machine.file("/sys/fs/cgroup/a/cpu.max", "50000 100000\n");

        let cpu = machine.hardware(Os::Linux).await.cpu.expect("a cpu");

        assert_eq!((cpu.cores, cpu.threads), (Some(1), 1));
    }

    #[tokio::test]
    async fn linux_cores_count_only_the_cpus_the_process_may_run_on() {
        let machine = Machine::new();
        machine.file("/proc/cpuinfo", CPUINFO);
        two_core_topology(&machine);

        let cpu = machine
            .hardware_on(Os::Linux, vec![0, 1])
            .await
            .cpu
            .expect("a cpu");

        assert_eq!((cpu.cores, cpu.threads), (Some(1), 2));
    }

    // --- tools and files ----------------------------------------------------------------

    #[tokio::test]
    async fn tools_are_the_ones_found_first_in_the_path_when_the_probe_is_made() {
        let machine = Machine::new();
        let first = machine.dir.path().join("first");
        let second = machine.bin();
        fs::create_dir_all(&first).expect("a second tools dir");
        machine.tool("uname", "echo x86_64");
        let at = first.join("uname");
        fs::write(&at, "#!/bin/sh\necho aarch64\n").expect("write a tool");
        fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).expect("runnable");

        let path = std::env::join_paths([&first, &second]).expect("a search path");
        let probe = Probe::new(Os::Linux, Some(machine.root()), Some(path));
        // The search path is read when the probe is made: removing the tool it found
        // afterwards does not send the probe to the next one.
        fs::remove_file(&at).expect("remove the first uname");

        let hardware = probe.hardware().await;

        assert_eq!(hardware.arch, None, "the uname found first is the one run");
    }

    #[tokio::test]
    async fn system_files_are_read_inside_the_test_root() {
        let machine = Machine::new();
        machine.file("/proc/meminfo", "MemTotal: 1024 kB\n");

        let hardware = machine.hardware(Os::Linux).await;

        assert_eq!(hardware.memory, Some(1024 * 1024));
        if cfg!(target_os = "linux") {
            assert!(
                Path::new("/proc/meminfo").exists(),
                "the real file is there too"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_threads_are_the_cpus_this_process_may_run_on_when_the_probe_is_made() {
        let probe = Probe::new(Os::Linux, None, Some(OsString::new()));

        let count = probe.affinity.map(|cpus| cpus.len());
        assert_eq!(count, Some(process_affinity() as usize));
    }

    #[tokio::test]
    async fn linux_cpu_is_unknown_without_a_thread_count() {
        let machine = Machine::new();
        machine.file("/proc/cpuinfo", CPUINFO);
        two_core_topology(&machine);

        let hardware = Probe::new(
            Os::Linux,
            Some(machine.root()),
            Some(machine.bin().into_os_string()),
        )
        .with_affinity(None)
        .hardware()
        .await;

        assert_eq!(hardware.cpu, None);
    }

    // --- usage --------------------------------------------------------------------------

    /// What a meter started on `machine` measures 10 seconds later, for a process that may
    /// run on the CPUs `affinity`, with `change` made to the machine in between.
    async fn usage_after(
        machine: &Machine,
        os: Os,
        affinity: Vec<u32>,
        change: impl FnOnce(&Machine),
    ) -> Usage {
        let probe = Probe::new(
            os,
            Some(machine.root()),
            Some(machine.bin().into_os_string()),
        )
        .with_affinity(Some(affinity));
        let start = Instant::now();
        let mut meter = Meter::start_at(probe, start);
        change(machine);
        meter.measure_at(start + Duration::from_secs(10)).await
    }

    /// A `/proc/stat` with the aggregate line and one line per CPU, each with its ten fields:
    /// user, nice, system, idle, iowait, irq, softirq, steal, guest and guest_nice.
    fn proc_stat(cpus: &[[u64; 10]]) -> String {
        let mut total = [0u64; 10];
        for cpu in cpus {
            for (sum, field) in total.iter_mut().zip(cpu) {
                *sum += field;
            }
        }
        let line = |name: String, fields: &[u64; 10]| {
            let fields: Vec<String> = fields.iter().map(u64::to_string).collect();
            format!("{name} {}\n", fields.join(" "))
        };
        let mut text = line("cpu".to_owned(), &total);
        for (n, cpu) in cpus.iter().enumerate() {
            text.push_str(&line(format!("cpu{n}"), cpu));
        }
        text.push_str("intr 12345 0 0\nctxt 999\nbtime 1700000000\n");
        text
    }

    /// Ticks of each kind added to `before`.
    fn plus(before: [u64; 10], added: [u64; 10]) -> [u64; 10] {
        let mut after = before;
        for (field, more) in after.iter_mut().zip(added) {
            *field += more;
        }
        after
    }

    const START: [u64; 10] = [100, 10, 50, 800, 5, 1, 1, 0, 0, 0];

    /// Busy is the used share of the ticks of the CPUs the node may run on: iowait counts as
    /// idle, steal as used, and guest time, which `user` and `nice` already hold, once.
    #[tokio::test]
    async fn usage_linux_busy_is_the_used_share_of_the_affinity_cpus_in_proc_stat() {
        let machine = Machine::new();
        machine.file("/proc/stat", &proc_stat(&[START, START, START]));

        let usage = usage_after(&machine, Os::Linux, vec![0, 1], |machine| {
            machine.file(
                "/proc/stat",
                &proc_stat(&[
                    // 300 used (user, nice, system, irq, softirq and steal) of 1000.
                    plus(START, [100, 50, 50, 500, 200, 25, 25, 50, 100, 20]),
                    // Idle all along.
                    plus(START, [0, 0, 0, 1000, 0, 0, 0, 0, 0, 0]),
                    // Busy all along, and not a CPU the node may run on.
                    plus(START, [1000, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
                ]),
            );
        })
        .await;

        assert_eq!(usage.busy, Some(15), "300 of 2000 ticks");
    }

    #[tokio::test]
    async fn usage_linux_busy_rounds_to_the_nearest_percent_with_halves_up() {
        for (used, expected) in [(4, 0), (5, 1), (994, 99), (995, 100), (1000, 100)] {
            let machine = Machine::new();
            machine.file("/proc/stat", &proc_stat(&[START]));

            let usage = usage_after(&machine, Os::Linux, vec![0], |machine| {
                let added = [used, 0, 0, 1000 - used, 0, 0, 0, 0, 0, 0];
                machine.file("/proc/stat", &proc_stat(&[plus(START, added)]));
            })
            .await;

            assert_eq!(usage.busy, Some(expected), "{used} of 1000 ticks used");
        }
    }

    #[tokio::test]
    async fn usage_linux_busy_is_unknown_when_proc_stat_cannot_say() {
        let missing = Machine::new();
        let usage = usage_after(&missing, Os::Linux, vec![0], |_| {}).await;
        assert_eq!(usage.busy, None, "no /proc/stat");

        let unchanged = Machine::new();
        unchanged.file("/proc/stat", &proc_stat(&[START]));
        let usage = usage_after(&unchanged, Os::Linux, vec![0], |_| {}).await;
        assert_eq!(usage.busy, None, "no tick passed");

        let garbled = Machine::new();
        garbled.file("/proc/stat", &proc_stat(&[START]));
        let usage = usage_after(&garbled, Os::Linux, vec![0], |machine| {
            machine.file("/proc/stat", "cpu0 lots of ticks\n");
        })
        .await;
        assert_eq!(usage.busy, None, "an unparseable /proc/stat");

        let elsewhere = Machine::new();
        elsewhere.file("/proc/stat", &proc_stat(&[START]));
        let usage = usage_after(&elsewhere, Os::Linux, vec![5], |machine| {
            machine.file("/proc/stat", &proc_stat(&[plus(START, [10; 10])]));
        })
        .await;
        assert_eq!(usage.busy, None, "none of the node's CPUs is listed");
    }

    /// The machine of [`limited`], whose CPUs are idle all along.
    fn limited_and_idle(cgroups: &str) -> Machine {
        let machine = limited(cgroups);
        machine.file("/proc/stat", &proc_stat(&[START; 4]));
        machine
    }

    fn idle_stat(machine: &Machine) {
        let idle = plus(START, [0, 0, 0, 1000, 0, 0, 0, 0, 0, 0]);
        machine.file("/proc/stat", &proc_stat(&[idle; 4]));
    }

    /// Under a cgroup v2 quota, busy is the usage of the cgroup that sets the smallest quota,
    /// over the CPU time that quota gives in the same time.
    #[tokio::test]
    async fn usage_linux_busy_is_the_cgroup_v2_usage_over_its_quota() {
        let machine = limited_and_idle("0::/a/b/c\n");
        machine.file("/sys/fs/cgroup/a/b/c/cpu.max", "max 100000\n");
        machine.file("/sys/fs/cgroup/a/b/cpu.max", "50000 100000\n");
        machine.file("/sys/fs/cgroup/a/cpu.max", "300000 100000\n");
        machine.file("/sys/fs/cgroup/a/b/c/cpu.stat", "usage_usec 0\n");
        machine.file(
            "/sys/fs/cgroup/a/b/cpu.stat",
            "usage_usec 1000000\nuser_usec 900000\nsystem_usec 100000\n",
        );
        machine.file("/sys/fs/cgroup/a/cpu.stat", "usage_usec 0\n");

        let usage = usage_after(&machine, Os::Linux, (0..THREADS).collect(), |machine| {
            idle_stat(machine);
            // 2.5 seconds of the 5 that half a CPU has in 10 seconds.
            machine.file(
                "/sys/fs/cgroup/a/b/cpu.stat",
                "usage_usec 3500000\nuser_usec 3000000\nsystem_usec 500000\n",
            );
            machine.file("/sys/fs/cgroup/a/b/c/cpu.stat", "usage_usec 9000000\n");
            machine.file("/sys/fs/cgroup/a/cpu.stat", "usage_usec 9000000\n");
        })
        .await;

        assert_eq!(usage.busy, Some(50));
    }

    #[tokio::test]
    async fn usage_linux_busy_under_a_quota_is_capped_at_100() {
        let machine = limited_and_idle("0::/a\n");
        machine.file("/sys/fs/cgroup/a/cpu.max", "50000 100000\n");
        machine.file("/sys/fs/cgroup/a/cpu.stat", "usage_usec 0\n");

        let usage = usage_after(&machine, Os::Linux, (0..THREADS).collect(), |machine| {
            idle_stat(machine);
            machine.file("/sys/fs/cgroup/a/cpu.stat", "usage_usec 20000000\n");
        })
        .await;

        assert_eq!(usage.busy, Some(100));
    }

    #[tokio::test]
    async fn usage_linux_busy_is_the_cgroup_v1_cpuacct_usage_over_its_quota() {
        let machine = limited_and_idle("5:cpuset:/s\n4:cpu,cpuacct:/docker/1234\n");
        machine.file(
            "/sys/fs/cgroup/cpu/docker/1234/cpu.cfs_quota_us",
            "200000\n",
        );
        machine.file(
            "/sys/fs/cgroup/cpu/docker/1234/cpu.cfs_period_us",
            "100000\n",
        );
        machine.file(
            "/sys/fs/cgroup/cpu/docker/1234/cpuacct.usage",
            "1000000000\n",
        );

        let usage = usage_after(&machine, Os::Linux, (0..THREADS).collect(), |machine| {
            idle_stat(machine);
            // 5 seconds of the 20 that 2 CPUs have in 10 seconds.
            machine.file(
                "/sys/fs/cgroup/cpu/docker/1234/cpuacct.usage",
                "6000000000\n",
            );
        })
        .await;

        assert_eq!(usage.busy, Some(25));
    }

    #[tokio::test]
    async fn usage_linux_busy_under_a_quota_is_unknown_without_the_cgroups_usage() {
        let machine = limited_and_idle("0::/a\n");
        machine.file("/sys/fs/cgroup/a/cpu.max", "50000 100000\n");

        let usage = usage_after(&machine, Os::Linux, (0..THREADS).collect(), |machine| {
            let busy = plus(START, [1000, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            machine.file("/proc/stat", &proc_stat(&[busy; 4]));
        })
        .await;

        assert_eq!(usage.busy, None);
    }

    #[tokio::test]
    async fn usage_linux_free_is_memavailable() {
        let machine = Machine::new();
        machine.file(
            "/proc/meminfo",
            "MemTotal:       33554432 kB\nMemFree:         1000000 kB\n",
        );

        let usage = usage_after(&machine, Os::Linux, vec![0], |machine| {
            machine.file(
                "/proc/meminfo",
                "MemTotal:       33554432 kB\nMemFree:         1000000 kB\n\
                 MemAvailable:   20971520 kB\n",
            );
        })
        .await;

        assert_eq!(usage.free, Some(20 * GIB), "read when measured");
    }

    #[tokio::test]
    async fn usage_linux_free_is_unknown_without_memavailable() {
        let missing = Machine::new();
        assert_eq!(
            usage_after(&missing, Os::Linux, vec![0], |_| {}).await.free,
            None
        );

        let garbled = Machine::new();
        garbled.file(
            "/proc/meminfo",
            "MemTotal: 1024 kB\nMemAvailable: lots kB\n",
        );
        assert_eq!(
            usage_after(&garbled, Os::Linux, vec![0], |_| {}).await.free,
            None
        );

        let limited = Machine::new();
        limited.file("/proc/meminfo", "MemTotal: 33554432 kB\n");
        limited.file("/proc/self/cgroup", "0::/a\n");
        limited.file("/sys/fs/cgroup/a/memory.max", "1073741824\n");
        limited.file("/sys/fs/cgroup/a/memory.current", "0\n");
        assert_eq!(
            usage_after(&limited, Os::Linux, vec![0], |_| {}).await.free,
            None,
            "a cgroup limit, and no MemAvailable",
        );
    }

    /// A machine with 20 GiB available and the node's cgroups named by `cgroups`.
    fn available(cgroups: &str) -> Machine {
        let machine = Machine::new();
        machine.file(
            "/proc/meminfo",
            "MemTotal:       33554432 kB\nMemAvailable:   20971520 kB\n",
        );
        machine.file("/proc/self/cgroup", cgroups);
        machine
    }

    #[tokio::test]
    async fn usage_linux_free_is_the_smallest_cgroup_v2_limit_minus_its_usage() {
        let machine = available("0::/a/b/c\n");
        machine.file("/sys/fs/cgroup/a/b/c/memory.max", "max\n");
        machine.file("/sys/fs/cgroup/a/b/c/memory.current", "1073741824\n");
        machine.file("/sys/fs/cgroup/a/b/memory.max", &format!("{}\n", 8 * GIB));
        machine.file(
            "/sys/fs/cgroup/a/b/memory.current",
            &format!("{}\n", 5 * GIB),
        );
        machine.file("/sys/fs/cgroup/a/memory.max", &format!("{}\n", 6 * GIB));
        machine.file("/sys/fs/cgroup/a/memory.current", &format!("{}\n", 2 * GIB));
        // A sibling's limit is not the node's.
        machine.file("/sys/fs/cgroup/a/other/memory.max", "1\n");
        machine.file("/sys/fs/cgroup/a/other/memory.current", "0\n");

        let usage = usage_after(&machine, Os::Linux, vec![0], |_| {}).await;

        assert_eq!(
            usage.free,
            Some(3 * GIB),
            "8 GiB less 5, below 6 less 2, and 20"
        );
    }

    #[tokio::test]
    async fn usage_linux_free_is_memavailable_when_it_is_below_every_limit() {
        let machine = available("0::/a\n");
        machine.file("/sys/fs/cgroup/a/memory.max", &format!("{}\n", 64 * GIB));
        machine.file("/sys/fs/cgroup/a/memory.current", &format!("{}\n", GIB));

        let usage = usage_after(&machine, Os::Linux, vec![0], |_| {}).await;

        assert_eq!(usage.free, Some(20 * GIB));
    }

    #[tokio::test]
    async fn usage_linux_free_is_the_smallest_cgroup_v1_limit_minus_its_usage() {
        let machine = available("12:cpu,cpuacct:/x\n11:memory:/docker/abc\n");
        machine.file(
            "/sys/fs/cgroup/memory/docker/abc/memory.limit_in_bytes",
            "9223372036854771712\n",
        );
        machine.file(
            "/sys/fs/cgroup/memory/docker/abc/memory.usage_in_bytes",
            "1073741824\n",
        );
        machine.file(
            "/sys/fs/cgroup/memory/docker/memory.limit_in_bytes",
            &format!("{}\n", 2 * GIB),
        );
        machine.file(
            "/sys/fs/cgroup/memory/docker/memory.usage_in_bytes",
            &format!("{}\n", 3 * GIB / 2),
        );

        let usage = usage_after(&machine, Os::Linux, vec![0], |_| {}).await;

        assert_eq!(usage.free, Some(GIB / 2));
    }

    #[tokio::test]
    async fn usage_linux_free_is_never_less_than_0() {
        let machine = available("0::/a\n");
        machine.file("/sys/fs/cgroup/a/memory.max", &format!("{}\n", GIB));
        machine.file("/sys/fs/cgroup/a/memory.current", &format!("{}\n", 2 * GIB));

        let usage = usage_after(&machine, Os::Linux, vec![0], |_| {}).await;

        assert_eq!(usage.free, Some(0));
    }

    /// A limit whose usage can't be read is skipped, as a limit that can't be read is.
    #[tokio::test]
    async fn usage_linux_free_skips_a_limit_whose_usage_cannot_be_read() {
        let machine = available("0::/a/b\n");
        machine.file("/sys/fs/cgroup/a/b/memory.max", &format!("{}\n", GIB));
        machine.file("/sys/fs/cgroup/a/b/memory.current", "lots\n");
        machine.file("/sys/fs/cgroup/a/memory.max", &format!("{}\n", 4 * GIB));
        machine.file("/sys/fs/cgroup/a/memory.current", &format!("{}\n", GIB));

        let usage = usage_after(&machine, Os::Linux, vec![0], |_| {}).await;

        assert_eq!(usage.free, Some(3 * GIB));
    }

    #[tokio::test]
    async fn usage_linux_gpu_free_is_nvidia_smi_memory_free_in_its_order() {
        let machine = Machine::new();
        machine.tool(
            "nvidia-smi",
            &format!(
                "[ \"$*\" = '--query-gpu=name,memory.total,memory.free --format=csv,noheader,nounits' ] || exit 9\n{}",
                prints(&[
                    "NVIDIA GeForce RTX 4090, 24564, 23040",
                    "Odd, Name, [N/A], [N/A]",
                    "Tesla T4, 15360, 1024",
                ]),
            ),
        );

        let usage = usage_after(&machine, Os::Linux, vec![0], |_| {}).await;

        assert_eq!(usage.gpus, [Some(23040 * MIB), None, Some(GIB)]);
    }

    #[tokio::test]
    async fn usage_linux_gpu_free_is_empty_without_nvidia_smi() {
        let missing = Machine::new();
        assert_eq!(
            usage_after(&missing, Os::Linux, vec![0], |_| {}).await.gpus,
            []
        );

        let failing = Machine::new();
        failing.tool(
            "nvidia-smi",
            "echo 'NVIDIA GeForce RTX 4090, 24564, 23040'\nexit 9",
        );
        assert_eq!(
            usage_after(&failing, Os::Linux, vec![0], |_| {}).await.gpus,
            []
        );
    }

    const VM_STAT: &[&str] = &[
        "Mach Virtual Memory Statistics: (page size of 16384 bytes)",
        "Pages free:                               12345.",
        "Pages active:                            100000.",
        "Pages inactive:                           20000.",
        "Pages speculative:                         3000.",
        "Pages throttled:                              0.",
        "Pages wired down:                         50000.",
        "Pages purgeable:                            700.",
    ];

    #[tokio::test]
    async fn usage_macos_free_is_free_inactive_and_speculative_pages_of_vm_stat() {
        let machine = Machine::new();
        machine.tool(
            "vm_stat",
            &format!("[ $# = 0 ] || exit 9\n{}", prints(VM_STAT)),
        );

        let usage = usage_after(&machine, Os::Macos, vec![0], |_| {}).await;

        assert_eq!(usage.free, Some((12345 + 20000 + 3000) * 16384));
        assert_eq!(usage.gpus, [], "a Mac's GPUs have no free memory to show");
    }

    #[tokio::test]
    async fn usage_macos_free_is_unknown_when_vm_stat_cannot_say() {
        let missing = Machine::new();
        assert_eq!(
            usage_after(&missing, Os::Macos, vec![0], |_| {}).await.free,
            None
        );

        let failing = Machine::new();
        failing.tool("vm_stat", &format!("{}\nexit 1", prints(VM_STAT)));
        assert_eq!(
            usage_after(&failing, Os::Macos, vec![0], |_| {}).await.free,
            None
        );

        let no_page_size = Machine::new();
        no_page_size.tool("vm_stat", &prints(&VM_STAT[1..]));
        assert_eq!(
            usage_after(&no_page_size, Os::Macos, vec![0], |_| {})
                .await
                .free,
            None,
        );

        let no_speculative = Machine::new();
        let lines: Vec<&str> = VM_STAT
            .iter()
            .copied()
            .filter(|line| !line.starts_with("Pages speculative"))
            .collect();
        no_speculative.tool("vm_stat", &prints(&lines));
        assert_eq!(
            usage_after(&no_speculative, Os::Macos, vec![0], |_| {})
                .await
                .free,
            None,
        );
    }
}
