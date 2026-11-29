//! `install.ps1`, the Windows installer, run the way the README tells a node owner to:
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
//! cases that run a real node, or a stub noos.exe: a small console program, compiled here with
//! Windows PowerShell's `Add-Type`, that prints its version, keeps its node's state in a file,
//! logs every run, and fails the commands it is told to. The stub is how a case gets a noos whose
//! `stop` or `start` fails, or an old and a new noos with different versions.
//!
//! Elsewhere, the script refuses to run, which a case checks with PowerShell 7 where it is
//! installed, as it is on CI's Linux and macOS runners.

use std::{fs, path::PathBuf};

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

/// The README's Install section before this installer, which stays as it was.
const README_INSTALL_BEFORE: &str = "\
## Install

Install with [gh](https://cli.github.com).

```sh
gh api repos/redrossa/noos/contents/install.sh \\
  -H \"Accept: application/vnd.github.raw\" | sh
```

Without gh, use a fine-grained GitHub token with **Contents: read** on
`redrossa/noos`, in `GITHUB_TOKEN`.

```sh
curl -fsSL -H \"Authorization: Bearer $GITHUB_TOKEN\" \\
  -H \"Accept: application/vnd.github.raw\" \\
  https://api.github.com/repos/redrossa/noos/contents/install.sh | sh
```

On Windows, download `noos-cli-x86_64-pc-windows-msvc.zip` from the latest
release, for example with gh, and unpack it. The folder in it holds
`noos.exe`: put that folder on your `PATH`.

```powershell
gh release download --repo redrossa/noos --pattern noos-cli-x86_64-pc-windows-msvc.zip
Expand-Archive noos-cli-x86_64-pc-windows-msvc.zip -DestinationPath .
```
";

#[test]
fn readme_install_section_ends_with_the_powershell_command() {
    // A Windows checkout may have the README with CRLF line endings.
    let readme = fs::read_to_string(repo().join("README.md"))
        .expect("read README.md")
        .replace("\r\n", "\n");
    let start = readme
        .find("## Install\n")
        .expect("README.md has an Install section");
    let rest = &readme[start..];
    let end = rest[1..].find("\n## ").map_or(rest.len(), |at| at + 2);
    let section = &rest[..end];

    assert_eq!(
        section,
        format!(
            "{README_INSTALL_BEFORE}\nOn Windows, in PowerShell:\n\n```powershell\n\
             irm https://raw.githubusercontent.com/redrossa/noos/main/install.ps1 | iex\n```\n\n"
        )
    );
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

#[cfg(windows)]
mod windows;
