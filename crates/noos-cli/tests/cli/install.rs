//! The README's Install section, and the installers it gives: `install.sh` on Linux and macOS,
//! in [`unix`], and `install.ps1` on Windows.
//!
//! `install.ps1`, the Windows installer, is run the way the README tells a node owner to:
//! `irm https://raw.githubusercontent.com/redrossa/noos/main/install.ps1 | iex`.
//!
//! On Windows, each case runs the script in Windows PowerShell 5.1 (`powershell.exe`), which
//! every Windows PC has, and in PowerShell 7 (`pwsh.exe`), and some in 32-bit Windows
//! PowerShell too. Most run it as `| iex` does, in a session that first shadows the cmdlets the
//! installer reaches outside the PC with: `Invoke-RestMethod` and `Invoke-WebRequest` answer from
//! a table of fake GitHub replies, and `Get-Item`, `New-Item` and `Set-ItemProperty` move the
//! user's and the machine's `Environment` keys to a registry key of the test's own. So no case
//! touches the network or the real PATH. The cases that run it with `-File` can't shadow
//! anything, so they stop before the network and the PATH: a dry run of a local archive, or a
//! failure.
//!
//! No release has the Windows zip yet, so the zips here are made by the tests, with
//! `NOOS_TEST_ARCHIVE` or as fake downloads. They hold either the noos.exe cargo built, for the
//! cases that run a real node, or a stub noos.exe: a small console program, also built by cargo,
//! from `tests/stub`, that prints its version, keeps its node's state in a file, logs every run,
//! and fails the commands it is told to. The stub is how a case gets a noos whose `stop` or
//! `start` fails, or an old and a new noos with different versions. The cases write no program
//! but copies of those cargo built: antivirus may remove a new program that isn't signed.
//!
//! Elsewhere, the script refuses to run, which a case checks with PowerShell 7 where it is
//! installed, as it is on CI's Linux and macOS runners.

use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

/// The release asset the installer downloads, on x64 and ARM64 alike.
#[cfg_attr(not(windows), allow(dead_code))]
const ZIP: &str = "noos-cli-x86_64-pc-windows-msvc.zip";

/// The repo root, where install.ps1 and the README are.
fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn install_ps1() -> PathBuf {
    repo().join("install.ps1")
}

/// `text` as a PowerShell string literal.
fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The README, around its Install section, which stays as it was.
const README_BEFORE_INSTALL: &str = "\
# Noös - Private distributed harness for personal assistant agents

Noös (pronounced noo-os) runs on your existing devices, as nodes, and meshes
them into one private network. A *network* is the set of nodes that trust each
other, and a node is in at most one of them. Each node collects your activities
to build a digital twin of you. The goal is to make personal assistant agents
more effective by being highly tailored to your identity and habits. Absolutely
no data is shared with external entities; you own your own compute and data! We
highly encourage you to use Noös with locally run models.

";

const README_AFTER_INSTALL: &str = "\
## Developing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT, see [LICENSE](LICENSE).
";

/// The README's Install section: one command for Linux and macOS, and one for Windows.
const README_INSTALL: &str = "\
## Install

On Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/redrossa/noos/main/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/redrossa/noos/main/install.ps1 | iex
```

";

/// The README split around its Install section: before, the section, after.
fn readme_parts() -> (String, String, String) {
    // A Windows checkout may have the README with CRLF line endings.
    let readme = fs::read_to_string(repo().join("README.md"))
        .expect("read README.md")
        .replace("\r\n", "\n");
    let start = readme
        .find("## Install\n")
        .expect("README.md has an Install section");
    let rest = &readme[start..];
    let end = rest[1..].find("\n## ").map_or(rest.len(), |at| at + 2);
    (
        readme[..start].to_owned(),
        rest[..end].to_owned(),
        rest[end..].to_owned(),
    )
}

#[test]
fn readme_install_section_ends_with_the_powershell_command() {
    let (_, section, _) = readme_parts();
    assert_eq!(section, README_INSTALL);
}

#[test]
fn readme_outside_the_install_section_is_unchanged() {
    let (before, _, after) = readme_parts();
    assert_eq!(before, README_BEFORE_INSTALL);
    assert_eq!(after, README_AFTER_INSTALL);
}

#[test]
fn install_ps1_is_plain_ascii() {
    // Windows PowerShell 5.1 reads a script file with no byte order mark in the PC's ANSI code
    // page, so anything but ASCII could read differently from one PC to the next.
    let script = fs::read(install_ps1()).expect("read install.ps1");
    assert!(script.is_ascii(), "install.ps1 is ASCII");
}

#[cfg(not(windows))]
mod elsewhere {
    //! install.ps1 in PowerShell 7 on Linux or macOS.

    use std::{
        path::PathBuf,
        process::{Command, Output},
    };

    use super::{install_ps1, ps_quote};

    /// PowerShell 7 from the PATH, or `None` after saying on stderr why the case checks nothing.
    /// CI's Linux and macOS runners have it, so there a missing pwsh fails the case instead.
    fn pwsh() -> Option<PathBuf> {
        let found = std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("pwsh"))
                .find(|pwsh| pwsh.is_file())
        });
        if found.is_none() {
            let on_ci = std::env::var_os("CI").is_some_and(|value| !value.is_empty());
            assert!(!on_ci, "CI's runners have PowerShell 7 as pwsh");
            eprintln!("skipped: install.ps1 needs PowerShell 7 as pwsh, which isn't on the PATH");
        }
        found
    }

    fn run(pwsh: &PathBuf, args: &[&str], install: &std::path::Path) -> Output {
        Command::new(pwsh)
            .args(["-NoLogo", "-NoProfile", "-NonInteractive"])
            .args(args)
            // Every other check would fail too: the platform is the first.
            .env("NOOS_VERSION", "latest")
            .env("NOOS_DRY_RUN", "yes")
            .env("NOOS_TEST_ARCHIVE", "noos.zip")
            .env("NOOS_INSTALL_DIR", install)
            .env("POWERSHELL_UPDATECHECK", "Off")
            .env("POWERSHELL_TELEMETRY_OPTOUT", "1")
            .output()
            .expect("run pwsh")
    }

    #[test]
    fn install_ps1_refuses_to_run_on_linux_and_macos() {
        let Some(pwsh) = pwsh() else { return };
        let dir = tempfile::tempdir().expect("a temp folder");
        let install = dir.path().join("bin");
        let error =
            "noos-install: error: install.ps1 is for Windows. On Linux and macOS, use install.sh\n";

        let script = install_ps1().display().to_string();
        let output = run(&pwsh, &["-File", &script], &install);
        assert_eq!(String::from_utf8_lossy(&output.stderr), error);
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
        assert_eq!(output.status.code(), Some(1), "-File exits 1");

        let command = format!(
            "Get-Content -Raw -LiteralPath {} | Invoke-Expression; \
             [Console]::Out.Write('still open'); exit $LASTEXITCODE",
            ps_quote(&script)
        );
        let output = run(&pwsh, &["-Command", &command], &install);
        assert_eq!(String::from_utf8_lossy(&output.stderr), error);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "still open",
            "| iex leaves the session running"
        );
        assert_eq!(output.status.code(), Some(1), "$LASTEXITCODE is 1");

        assert!(!install.exists(), "no install folder was created");
    }
}

// --- The stub noos the Windows cases install ------------------------------------------------------

/// A stub noos the Windows cases install, `noos-test-stub-old` or `noos-test-stub-new`. Cargo
/// builds them, as it builds noos, so the cases write no program of their own while they run,
/// which antivirus may remove. They are plain Rust, so they are checked on every platform.
fn stub(name: &str) -> PathBuf {
    let built = match name {
        "noos-test-stub-old" => option_env!("CARGO_BIN_EXE_noos-test-stub-old"),
        "noos-test-stub-new" => option_env!("CARGO_BIN_EXE_noos-test-stub-new"),
        _ => panic!("no stub {name}"),
    };
    PathBuf::from(built.unwrap_or_else(|| panic!("cargo built no {name} for the tests")))
}

/// Runs a stub with one argument and `envs`.
fn run_stub(name: &str, arg: &str, envs: &[(&str, &std::path::Path)]) -> Output {
    let exe = stub(name);
    assert!(exe.is_file(), "cargo built {}", exe.display());
    Command::new(&exe)
        .arg(arg)
        .env_remove("STUB_NOOS_FAIL")
        .env_remove("STUB_NOOS_LOG")
        .env_remove("STUB_NOOS_STATE")
        .envs(envs.iter().copied())
        .output()
        .expect("run a stub")
}

#[test]
fn installer_stubs_are_cargo_built_with_their_versions() {
    for (name, version) in [
        ("noos-test-stub-old", "0.0.1"),
        ("noos-test-stub-new", "9.8.7"),
    ] {
        let output = run_stub(name, "--version", &[]);
        assert_eq!(output.status.code(), Some(0), "{name} --version exits 0");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("noos {version}\n")
        );
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    }
}

#[test]
fn installer_stub_keeps_its_state_logs_and_fails_as_told() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let state = dir.path().join("state");
    let log = dir.path().join("log");
    let home = dir.path().join("home");
    let envs = [
        ("STUB_NOOS_STATE", state.as_path()),
        ("STUB_NOOS_LOG", log.as_path()),
        ("NOOS_HOME", home.as_path()),
    ];
    let old = "noos-test-stub-old";
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();

    let output = run_stub(old, "status", &envs);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stdout), "not running\n");
    assert_eq!(text(&output.stderr), "stub noos 0.0.1 status on stderr\n");

    let output = run_stub("noos-test-stub-new", "start", &envs);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stdout), "stub noos 9.8.7 start on stdout\n");
    assert_eq!(text(&output.stderr), "stub noos 9.8.7 start on stderr\n");
    assert_eq!(fs::read_to_string(&state).unwrap(), "running");
    assert_eq!(text(&run_stub(old, "status", &envs).stdout), "running\n");

    let failing = [
        &envs[..],
        &[("STUB_NOOS_FAIL", "9.8.7:start 0.0.1:stop".as_ref())],
    ]
    .concat();
    let output = run_stub(old, "stop", &failing);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a stop it is told to fail exits 1"
    );
    assert_eq!(fs::read_to_string(&state).unwrap(), "running");

    let output = run_stub(old, "stop", &envs);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&state).unwrap(), "not running");

    assert_eq!(run_stub(old, "other", &envs).status.code(), Some(2));

    let runs: Vec<String> = fs::read_to_string(&log)
        .expect("the stub logged its runs")
        .lines()
        .map(|line| {
            let mut fields = line.splitn(3, ' ');
            let (version, command) = (fields.next().unwrap(), fields.next().unwrap());
            let rest = fields.next().unwrap();
            assert!(
                rest.ends_with(&format!(" {}", home.display())),
                "the log line ends with NOOS_HOME: {line}"
            );
            format!("{version} {command}")
        })
        .collect();
    assert_eq!(
        runs,
        [
            "0.0.1 status",
            "9.8.7 start",
            "0.0.1 status",
            "0.0.1 stop",
            "0.0.1 stop",
            "0.0.1 other",
        ]
    );
}

#[cfg(unix)]
mod unix;

#[cfg(windows)]
// Windows' `GetLongPathNameW` and `GetShortPathNameW`, which std doesn't wrap.
#[allow(unsafe_code)]
mod windows;
