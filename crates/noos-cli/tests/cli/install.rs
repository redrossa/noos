use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

#[cfg_attr(not(windows), allow(dead_code))]
const ZIP: &str = "noos-cli-x86_64-pc-windows-msvc.zip";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn install_ps1() -> PathBuf {
    repo().join("install.ps1")
}

fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

const README_INSTALL: [&str; 2] = [
    "\
On Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/redrossa/noos/main/install.sh | sh
```
",
    "\
On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/redrossa/noos/main/install.ps1 | iex
```
",
];

fn readme() -> String {
    fs::read_to_string(repo().join("README.md"))
        .expect("read README.md")
        .replace("\r\n", "\n")
}

#[test]
fn readme_gives_the_install_commands_unchanged() {
    let readme = readme();
    for command in README_INSTALL {
        assert!(readme.contains(command), "README.md lacks:\n{command}");
    }
}

#[test]
fn readme_links_to_contributing_and_the_license() {
    let readme = readme();
    for link in ["](CONTRIBUTING.md)", "](LICENSE)"] {
        assert!(
            readme.contains(link),
            "README.md has no link ending in {link}"
        );
    }
}

#[test]
fn install_ps1_is_plain_ascii() {
    let script = fs::read(install_ps1()).expect("read install.ps1");
    assert!(script.is_ascii(), "install.ps1 is ASCII");
}

#[cfg(not(windows))]
mod elsewhere {

    use std::{
        path::PathBuf,
        process::{Command, Output},
    };

    use super::{install_ps1, ps_quote};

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

fn stub(name: &str) -> PathBuf {
    let built = match name {
        "noos-test-stub-old" => option_env!("CARGO_BIN_EXE_noos-test-stub-old"),
        "noos-test-stub-new" => option_env!("CARGO_BIN_EXE_noos-test-stub-new"),
        _ => panic!("no stub {name}"),
    };
    PathBuf::from(built.unwrap_or_else(|| panic!("cargo built no {name} for the tests")))
}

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

mod registry;

#[cfg(unix)]
mod unix;

#[cfg(windows)]
pub(crate) mod windows;
