use std::{
    thread,
    time::{Duration, Instant},
};

use noos_node::Config;

use crate::common::{POLL, READY_TIMEOUT, shutdown_node};

#[derive(Debug)]
pub struct NodeWatch(u32);

impl NodeWatch {
    pub fn of(config: &Config) -> Self {
        Self(
            node_pid(config)
                .unwrap_or_else(|| panic!("no node process runs in {}", config.data_dir.display())),
        )
    }

    pub fn running(&self) -> bool {
        runs(self.0)
    }
}

pub fn stop(config: &Config) {
    let pid = node_pid(config);
    let shut_down = shutdown_node(config).is_ok();
    let Some(pid) = pid else { return };
    if shut_down && exits_within(pid, READY_TIMEOUT) {
        return;
    }

    end(pid);
    let ended = exits_within(pid, READY_TIMEOUT);
    if thread::panicking() {
        return;
    }
    assert!(
        ended,
        "the node {pid} in {} still runs after it was ended",
        config.data_dir.display(),
    );
    assert!(
        !shut_down,
        "the node {pid} in {} still ran {READY_TIMEOUT:?} after its shutdown, so it was ended",
        config.data_dir.display(),
    );
}

fn exits_within(pid: u32, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while runs(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL);
    }
    true
}

#[cfg(unix)]
fn is_node<S: AsRef<str>>(args: &[S]) -> bool {
    args.get(1).is_some_and(|arg| arg.as_ref() == "start")
        && args.iter().any(|arg| arg.as_ref() == "--foreground")
}

#[cfg(target_os = "linux")]
pub fn node_pid(config: &Config) -> Option<u32> {
    crate::common::node_processes(config)
        .into_iter()
        .find(|process| is_node(&process.args))
        .map(|process| process.pid)
}

#[cfg(target_os = "macos")]
pub fn node_pid(config: &Config) -> Option<u32> {
    let home = format!("{}={}", noos_node::ENV_HOME, config.data_dir.display());
    let output = std::process::Command::new("ps")
        .args(["-A", "-wwE", "-o", "pid=,command="])
        .output()
        .expect("run `ps` to list processes");
    assert!(output.status.success(), "`ps -A -wwE` failed: {output:?}");

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let words: Vec<&str> = words.collect();
            (is_node(&words) && words.contains(&home.as_str())).then_some(pid)
        })
}

#[cfg(unix)]
fn runs(pid: u32) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("run `ps` to check a process");
    let stat = String::from_utf8_lossy(&output.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.starts_with('Z')
}

#[cfg(unix)]
fn end(pid: u32) {
    use rustix::process::{Pid, Signal, kill_process};

    if let Some(pid) = Pid::from_raw(pid.try_into().expect("a process ID")) {
        let _ = kill_process(pid, Signal::KILL);
    }
}

#[cfg(windows)]
pub fn node_pid(config: &Config) -> Option<u32> {
    let deadline = Instant::now() + READY_TIMEOUT;
    let pipe = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&config.socket_path)
        {
            Ok(pipe) => break pipe,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) if Instant::now() >= deadline => return None,
            Err(_) => thread::sleep(POLL),
        }
    };

    let pid = noos_sys::testing::pipe_server_pid(&pipe).ok()?;
    (pid != std::process::id()).then_some(pid)
}

#[cfg(windows)]
fn runs(pid: u32) -> bool {
    !noos_sys::testing::wait_for_exit(pid, Duration::ZERO)
}

#[cfg(windows)]
fn end(pid: u32) {
    let _ = noos_sys::testing::terminate(pid);
}
