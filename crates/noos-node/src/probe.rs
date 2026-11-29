//! Reading the machine a node runs on: what [`Hardware`] it has.

use std::{ffi::OsString, path::PathBuf};

use crate::Hardware;

/// The operating systems a node reads hardware on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Os {
    Linux,
    Macos,
}

impl Os {
    /// The system this build of noos runs on.
    pub(crate) fn host() -> Os {
        if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        }
    }
}

/// How to read one machine.
#[derive(Debug, Clone)]
pub(crate) struct Probe {
    os: Os,
    root: Option<PathBuf>,
    path: Option<OsString>,
}

impl Probe {
    /// A probe for `os`, reading system files inside `root` when it is set, and running the
    /// tools found first in `path`, or in this process's `PATH` when it is `None`.
    pub(crate) fn new(os: Os, root: Option<PathBuf>, path: Option<OsString>) -> Probe {
        Probe { os, root, path }
    }

    /// Read the machine.
    pub(crate) async fn hardware(&self) -> Hardware {
        let _ = (&self.os, &self.root, &self.path);
        todo!("read the machine")
    }
}

#[cfg(test)]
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
            Probe::new(os, Some(self.root()), Some(self.bin().into_os_string()))
                .hardware()
                .await
        }
    }

    /// How many CPUs this test process may run on, which is what a node started from it
    /// counts as its threads.
    fn allowed_cpus() -> u32 {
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
                threads: allowed_cpus(),
            }),
        );
    }

    #[tokio::test]
    async fn linux_cores_count_distinct_package_and_core_pairs() {
        let machine = Machine::new();
        machine.file("/proc/cpuinfo", CPUINFO);
        // CPUs 0 and 2 to 3: the same core ID in two packages is two cores.
        machine.file("/sys/devices/system/cpu/online", "0,2-3\n");
        for (cpu, package, core) in [(0, 0, 0), (1, 0, 5), (2, 1, 0), (3, 1, 0)] {
            let dir = format!("/sys/devices/system/cpu/cpu{cpu}/topology");
            machine.file(
                &format!("{dir}/physical_package_id"),
                &format!("{package}\n"),
            );
            machine.file(&format!("{dir}/core_id"), &format!("{core}\n"));
        }

        let cpu = machine.hardware(Os::Linux).await.cpu.expect("a cpu");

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

        assert_eq!(cpu.cores, None, "one online CPU lacks its core_id");
        assert_eq!(cpu.threads, allowed_cpus());

        let no_online = Machine::new();
        no_online.file("/proc/cpuinfo", CPUINFO);
        let cpu = no_online.hardware(Os::Linux).await.cpu.expect("a cpu");
        assert_eq!(cpu.cores, None, "no list of online CPUs");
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

    // --- tools and files ----------------------------------------------------------------

    #[tokio::test]
    async fn tools_are_the_ones_found_first_in_the_path_when_the_probe_is_made() {
        let machine = Machine::new();
        let first = machine.dir.path().join("first");
        let second = machine.bin();
        fs::create_dir_all(&first).expect("a second tools dir");
        machine.tool("uname", "echo second");
        let at = first.join("uname");
        fs::write(&at, "#!/bin/sh\necho first\n").expect("write a tool");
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
        assert!(
            Path::new("/proc/meminfo").exists(),
            "the real file is there too"
        );
    }
}
