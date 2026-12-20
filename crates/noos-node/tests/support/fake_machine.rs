use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use tempfile::TempDir;

pub struct FakeMachine {
    dir: TempDir,
}

impl FakeMachine {
    pub fn new() -> FakeMachine {
        let dir = tempfile::tempdir().expect("a temp dir for a machine");
        fs::create_dir_all(dir.path().join("root")).expect("a test root");
        fs::create_dir_all(dir.path().join("bin")).expect("a tools dir");
        FakeMachine { dir }
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    pub fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    pub fn outside(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn inside(&self, path: &str) -> PathBuf {
        self.root().join(path.trim_start_matches('/'))
    }

    pub fn file(&self, path: &str, contents: &str) {
        let at = self.inside(path);
        fs::create_dir_all(at.parent().expect("a parent")).expect("the file's directory");
        fs::write(at, contents).expect("write a system file");
    }

    pub fn dir_at(&self, path: &str) {
        fs::create_dir_all(self.inside(path)).expect("a directory in the root");
    }

    pub fn tool(&self, name: &str, script: &str) {
        write_tool(&self.bin(), name, script);
    }
}

pub fn write_tool(dir: &Path, name: &str, script: &str) {
    fs::create_dir_all(dir).expect("a tools dir");
    let at = dir.join(name);
    fs::write(&at, format!("#!/bin/sh\n{script}\n")).expect("write a tool");
    fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).expect("make it runnable");
}

pub fn allowed_cpu_list() -> Vec<u32> {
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

pub fn allowed_cpus() -> u32 {
    u32::try_from(allowed_cpu_list().len()).expect("a CPU count")
}
