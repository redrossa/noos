use std::{
    ffi::OsString,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
pub enum Refusal {
    WrongPassword,
    Cancelled,
    AtThePrompt,
}

pub struct SudoStub {
    dir: TempDir,
}

impl SudoStub {
    pub fn new(refusal: Refusal) -> Self {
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

    pub fn path(&self) -> OsString {
        std::env::join_paths(std::iter::once(self.dir.path().to_path_buf()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .expect("a PATH")
    }

    pub fn ran(&self) -> bool {
        self.dir.path().join("runs").exists()
    }

    pub fn interrupted(&self, mut command: Command, what: &str) -> Output {
        command
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn().expect("run the noos binary");
        let deadline = Instant::now() + WAIT;
        while !self.ran() {
            assert!(Instant::now() < deadline, "`noos {what}` ran sudo");
            thread::sleep(Duration::from_millis(50));
        }
        thread::sleep(Duration::from_millis(500));
        let interrupted = Command::new("kill")
            .args(["-s", "INT", "--", &format!("-{}", child.id())])
            .status()
            .expect("run kill");
        assert!(interrupted.success(), "interrupt the group");
        child.wait_with_output().expect("wait for noos")
    }
}
