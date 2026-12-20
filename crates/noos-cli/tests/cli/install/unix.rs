//! install.sh on Linux and macOS, run the way the README tells a node owner to:
//! `curl -fsSL https://raw.githubusercontent.com/redrossa/noos/main/install.sh | sh`, which is
//! `sh -s -- ARGS` with the script on stdin.
//!
//! Each case runs it in an empty environment whose PATH holds a few base tools and stubs:
//! `uname` answers the platform a case asks for, `curl` answers from a folder of fake GitHub
//! replies, keyed by URL, and `gh`, when a case has it, answers like a logged-in or logged-out
//! gh. Every stub logs how it was run, so a case can tell which URLs were fetched and that gh
//! never ran. No case touches the network or the user's PATH.
//!
//! The release archives are made here, once, with a stub `noos` inside: it prints its version,
//! answers `status` as the case asks, and logs every run.

use std::{
    ffi::OsString,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
};

use serde_json::json;
use tempfile::TempDir;

use super::repo;
use crate::common::output_showing_node_log;

const LATEST: &str = "v1.2.3";
const OLDER: &str = "v1.0.0";
const TARGET: &str = "x86_64-unknown-linux-musl";
const ARCHIVE: &str = "noos-cli-x86_64-unknown-linux-musl.tar.xz";
const SHA: &str = "noos-cli-x86_64-unknown-linux-musl.tar.xz.sha256";
const API: &str = "https://api.github.com/repos/redrossa/noos/releases";
const DOWNLOADS: &str = "https://github.com/redrossa/noos/releases/download";
const TOKEN: &str = "github_pat_11TESTTOKEN_never_send_me";
const LOCAL: &str = "(from the local archive)";

/// The platforms install.sh supports, as `uname -s`, `uname -m` and the release target.
const PLATFORMS: [(&str, &str, &str); 5] = [
    ("Linux", "x86_64", "x86_64-unknown-linux-musl"),
    ("Linux", "aarch64", "aarch64-unknown-linux-musl"),
    ("Linux", "arm64", "aarch64-unknown-linux-musl"),
    ("Darwin", "arm64", "aarch64-apple-darwin"),
    ("Darwin", "x86_64", "x86_64-apple-darwin"),
];

const TARGETS: [&str; 4] = [
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
];

/// What install.sh may use besides the stubs: tools every Linux and macOS has. `sh` is the
/// system's own.
const BASE_TOOLS: [&str; 15] = [
    "awk",
    "cat",
    "chmod",
    "cp",
    "grep",
    "mkdir",
    "mktemp",
    "mv",
    "rm",
    "sed",
    "tar",
    "tr",
    "xz",
    "sha256sum",
    "shasum",
];

/// The `--help` text, all of it.
const HELP: &str = "\
Install noos from the latest release of redrossa/noos.

Usage: ... | sh -s -- [OPTIONS]

Options:
  --dry-run   Print the target, version, download URL and install path, and change nothing
  -h, --help  Print this help

Environment:
  NOOS_VERSION       The release to install, as vX.Y.Z (default: the latest)
  NOOS_INSTALL_DIR   Where to install noos (default: $HOME/.local/bin)
  NOOS_TEST_ARCHIVE  For tests only: install this local noos-cli-<target>.tar.xz, with
                     its .sha256 beside it, instead of downloading a release
";

fn say(message: &str) -> String {
    format!("noos-install: {message}")
}

fn error(message: &str) -> String {
    format!("noos-install: error: {message}")
}

fn install_sh() -> PathBuf {
    repo().join("install.sh")
}

fn write_exe(path: &Path, text: &str) {
    fs::write(path, text).expect("write a stub");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod a stub");
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create a folder");
    for entry in fs::read_dir(from).expect("read a folder") {
        let entry = entry.expect("read a folder entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("a file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy a file");
        }
    }
}

/// A tool from this machine's PATH.
fn host_tool(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|tool| tool.is_file())
    })
}

// --- Stubs -----------------------------------------------------------------------------------

const UNAME: &str = r#"#!/bin/sh
case $1 in
    -s) echo "$STUB_UNAME_S" ;;
    -m) echo "$STUB_UNAME_M" ;;
    *) echo "uname stub: unexpected $*" >&2; exit 1 ;;
esac
"#;

/// gh: logs every run. `auth status` answers `STUB_GH_AUTH` (0 is logged in), and anything else
/// fails, so an installer that leaned on gh would behave differently with it.
const GH: &str = r#"#!/bin/sh
printf 'gh %s\n' "$*" >>"$STUB_LOG"
case "$1 $2" in
    "auth status") exit "${STUB_GH_AUTH:-0}" ;;
    "auth token") echo "$STUB_GH_TOKEN" ;;
    *) echo "gh stub: no network" >&2; exit 1 ;;
esac
"#;

/// curl: logs its arguments, and any config it reads on stdin, then answers the URL from
/// `STUB_WEB`/<url without https://>. A file there is a 200 with that body, a `.status` file
/// beside it is that HTTP status, and anything else is a 404. `STUB_OFFLINE` fails as with no
/// network. `-f` turns an HTTP error into exit 22, and `-w` prints `%{http_code}` as curl does.
const CURL: &str = r#"#!/bin/sh
{
    printf curl
    for arg in "$@"; do printf ' %s' "$arg"; done
    printf '\n'
} >>"$STUB_LOG"
out= url= fail=no write=
while [ $# -gt 0 ]; do
    case $1 in
        -K | --config)
            shift
            if [ "$1" = - ]; then printf 'curl config: %s\n' "$(cat)" >>"$STUB_LOG"
            else printf 'curl config file: %s\n' "$(cat "$1")" >>"$STUB_LOG"; fi
            ;;
        -o | --output) shift; out=$1 ;;
        -w | --write-out) shift; write=$1 ;;
        -H | --header | --proto | --proto-redir | -u | --user | -A | --user-agent | -e) shift ;;
        --fail) fail=yes ;;
        --*) ;;
        -*f*) fail=yes ;;
        -*) ;;
        *) url=$1 ;;
    esac
    shift
done
printf 'url %s\n' "$url" >>"$STUB_LOG"
if [ -n "${STUB_OFFLINE:-}" ]; then
    echo "curl: (6) Could not resolve host" >&2
    exit 6
fi
file=$STUB_WEB/${url#https://}
if [ -f "$file.status" ]; then code=$(cat "$file.status")
elif [ -f "$file" ]; then code=200
else code=404; fi
if [ "$code" != 200 ]; then
    if [ "$fail" = yes ]; then
        echo "curl: (22) The requested URL returned error: $code" >&2
        exit 22
    fi
    file=$STUB_WEB/error.json
fi
if [ -n "$out" ]; then cp "$file" "$out"; else cat "$file"; fi
if [ -n "$write" ]; then
    printf "$(printf '%s' "$write" | sed "s/%{http_code}/$code/g")"
fi
"#;

/// The noos in each archive: says its version and logs every run. `status` answers `STUB_NODE`:
/// `running`, `fail` to fail, and anything else is `not running`.
fn noos_stub(version: &str, target: &str) -> String {
    format!(
        r#"#!/bin/sh
# target: {target}
printf 'noos %s\n' "$*" >>"$STUB_LOG"
case $1 in
    --version) echo "noos {version}" ;;
    status)
        case ${{STUB_NODE:-}} in
            running) echo running ;;
            fail) echo "noos: unexpected" >&2; exit 1 ;;
            *) echo "not running" ;;
        esac
        ;;
    stop | start) ;;
    *) exit 2 ;;
esac
"#
    )
}

/// The fake web, made once: GitHub's API answers about two releases, and their assets.
fn web() -> &'static Path {
    static WEB: OnceLock<TempDir> = OnceLock::new();
    WEB.get_or_init(|| {
        let dir = tempfile::tempdir().expect("a temp folder");
        let web = dir.path();
        fs::write(
            web.join("error.json"),
            json!({ "message": "Not Found", "status": "404" }).to_string(),
        )
        .expect("write the error answer");
        let api = web.join("api.github.com/repos/redrossa/noos/releases");
        fs::create_dir_all(api.join("tags")).expect("create the API folder");
        for tag in [OLDER, LATEST] {
            let downloads = web
                .join("github.com/redrossa/noos/releases/download")
                .join(tag);
            fs::create_dir_all(&downloads).expect("create a release folder");
            let mut assets = Vec::new();
            for target in TARGETS {
                let stage = dir.path().join("stage").join(tag);
                let folder = stage.join(format!("noos-cli-{target}"));
                fs::create_dir_all(&folder).expect("create an archive folder");
                write_exe(&folder.join("noos"), &noos_stub(&tag[1..], target));
                let name = format!("noos-cli-{target}.tar.xz");
                let status = Command::new("tar")
                    .arg("-cJf")
                    .arg(downloads.join(&name))
                    .arg("-C")
                    .arg(&stage)
                    .arg(format!("noos-cli-{target}"))
                    .status()
                    .expect("run tar");
                assert!(status.success(), "tar made {name}");
                let mut sum = if host_tool("sha256sum").is_some() {
                    Command::new("sha256sum")
                } else {
                    let mut shasum = Command::new("shasum");
                    shasum.args(["-a", "256"]);
                    shasum
                };
                let sum = sum
                    .arg(downloads.join(&name))
                    .output()
                    .expect("hash an archive");
                let hex = String::from_utf8_lossy(&sum.stdout)[..64].to_string();
                fs::write(
                    downloads.join(format!("{name}.sha256")),
                    format!("{hex} *{name}\n"),
                )
                .expect("write a .sha256");
                for asset in [format!("{name}.sha256"), name] {
                    assets.push(json!({
                        "name": asset,
                        "uploader": { "login": "github-actions[bot]", "id": 41_898_282 },
                        "browser_download_url": format!("{DOWNLOADS}/{tag}/{asset}"),
                    }));
                }
            }
            let release = json!({
                "id": 1,
                // Free text that names an asset itself, which only a reader of JSON paths
                // tells apart from the assets.
                "body": format!("Not fields: \"name\": \"{ARCHIVE}\", \"tag_name\": \"v6.6.6\" }}"),
                "tag_name": tag,
                "name": tag,
                "assets": assets,
            });
            let text = serde_json::to_string_pretty(&release).expect("a release as JSON");
            fs::write(api.join("tags").join(tag), &text).expect("write a release");
            if tag == LATEST {
                fs::write(api.join("latest"), &text).expect("write the latest release");
            }
        }
        dir
    })
    .path()
}

// --- Cases -----------------------------------------------------------------------------------

/// How install.sh ended.
struct Run {
    code: Option<i32>,
    stderr: String,
}

impl Run {
    fn lines(&self) -> Vec<String> {
        self.stderr.lines().map(str::to_owned).collect()
    }

    fn assert(&self, code: i32, lines: &[String]) {
        assert_eq!(self.lines(), lines, "stderr");
        assert_eq!(self.code, Some(code), "exit code; stderr:\n{}", self.stderr);
    }

    /// Fails with `message` as the last line.
    fn assert_fails_with(&self, message: &str) {
        assert_eq!(
            self.lines().last().map(String::as_str),
            Some(error(message).as_str()),
            "last line; stderr:\n{}",
            self.stderr
        );
        assert_eq!(self.code, Some(1), "exit code; stderr:\n{}", self.stderr);
    }
}

/// One run's world: a PATH of base tools and stubs, a home, a TMPDIR, and the fake web.
struct Case {
    dir: TempDir,
    env: Vec<(String, OsString)>,
    removed: Vec<String>,
}

impl Case {
    /// Linux on `x86_64`, no gh, no `GITHUB_TOKEN`, the default install folder off the PATH.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temp folder");
        let root = dir.path();
        let bin = root.join("bin");
        for sub in ["bin", "home", "tmp"] {
            fs::create_dir_all(root.join(sub)).expect("create a case folder");
        }
        symlink("/bin/sh", bin.join("sh")).expect("link sh");
        for tool in BASE_TOOLS {
            if let Some(found) = host_tool(tool) {
                symlink(found, bin.join(tool)).expect("link a base tool");
            }
        }
        write_exe(&bin.join("uname"), UNAME);
        write_exe(&bin.join("curl"), CURL);
        fs::write(root.join("log"), "").expect("create the log");
        copy_tree(web(), &root.join("web"));
        let mut case = Case {
            dir,
            env: Vec::new(),
            removed: Vec::new(),
        };
        case.platform("Linux", "x86_64");
        case
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    fn install_dir(&self) -> PathBuf {
        self.home().join(".local/bin")
    }

    fn env(&mut self, key: &str, value: impl Into<OsString>) -> &mut Self {
        self.env.retain(|(name, _)| name != key);
        self.env.push((key.to_owned(), value.into()));
        self
    }

    /// Leaves `key`, such as HOME, out of the environment.
    fn unset(&mut self, key: &str) -> &mut Self {
        self.env.retain(|(name, _)| name != key);
        self.removed.push(key.to_owned());
        self
    }

    fn platform(&mut self, os: &str, arch: &str) -> &mut Self {
        self.env("STUB_UNAME_S", os).env("STUB_UNAME_M", arch)
    }

    fn without(&self, tool: &str) {
        fs::remove_file(self.root().join("bin").join(tool)).expect("remove a tool");
    }

    /// gh on the PATH, logged in or not.
    fn with_gh(&mut self, logged_in: bool) -> &mut Self {
        write_exe(&self.root().join("bin/gh"), GH);
        self.env("STUB_GH_AUTH", if logged_in { "0" } else { "1" })
            .env("STUB_GH_TOKEN", TOKEN)
    }

    /// The fake web's file for `url`.
    fn web(&self, url: &str) -> PathBuf {
        self.root()
            .join("web")
            .join(url.strip_prefix("https://").expect("an https URL"))
    }

    /// Makes `url` answer with an HTTP `status`.
    fn status(&self, url: &str, status: u16) {
        let file = self.web(url);
        fs::create_dir_all(file.parent().expect("a parent")).expect("create a web folder");
        fs::write(
            file.with_file_name(format!(
                "{}.status",
                file.file_name().expect("a name").to_string_lossy()
            )),
            status.to_string(),
        )
        .expect("write a status");
    }

    /// Rewrites the API's answer at `url`.
    fn edit(&self, url: &str, edit: impl FnOnce(String) -> String) {
        let file = self.web(url);
        let text = fs::read_to_string(&file).expect("read an answer");
        fs::write(&file, edit(text)).expect("write an answer");
    }

    /// Removes the asset `name` from the release's list of assets.
    fn drop_asset(&self, url: &str, name: &str) {
        let file = self.web(url);
        let mut release: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&file).expect("read a release"))
                .expect("a release");
        release["assets"]
            .as_array_mut()
            .expect("assets")
            .retain(|asset| asset["name"] != name);
        fs::write(&file, release.to_string()).expect("write a release");
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root().join("log")).expect("read the log")
    }

    /// The URLs curl was asked for, in order.
    fn urls(&self) -> Vec<String> {
        self.log()
            .lines()
            .filter_map(|line| line.strip_prefix("url "))
            .map(str::to_owned)
            .collect()
    }

    fn run(&self, args: &[&str]) -> Run {
        let root = self.root();
        let mut command = Command::new(root.join("bin/sh"));
        command
            .args(["-s", "--"])
            .args(args)
            .env_clear()
            .env("PATH", root.join("bin"))
            .env("HOME", self.home())
            .env("TMPDIR", root.join("tmp"))
            .env("STUB_LOG", root.join("log"))
            .env("STUB_WEB", root.join("web"));
        for key in &self.removed {
            command.env_remove(key);
        }
        command
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::from(
                fs::File::open(install_sh()).expect("open install.sh"),
            ));
        // install.sh passes on what `noos start` prints when it restarts a node.
        let output = output_showing_node_log(&mut command).expect("run install.sh");
        let run = Run {
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "",
            "nothing on stdout"
        );
        let left: Vec<_> = fs::read_dir(root.join("tmp"))
            .expect("read TMPDIR")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert!(left.is_empty(), "left in TMPDIR: {left:?}");
        run
    }

    /// The version and target of the noos installed in `dir`, the only file there.
    fn installed_in(dir: &Path) -> (String, String) {
        let names: Vec<_> = fs::read_dir(dir)
            .expect("read the install folder")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(names, ["noos"], "the install folder holds only noos");
        let text = fs::read_to_string(dir.join("noos")).expect("read the installed noos");
        let version = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("--version) echo \"noos "))
            .and_then(|rest| rest.strip_suffix("\" ;;"))
            .expect("a stub noos")
            .to_owned();
        let target = text
            .lines()
            .find_map(|line| line.strip_prefix("# target: "))
            .expect("a stub noos")
            .to_owned();
        (version, target)
    }

    fn installed(&self) -> (String, String) {
        Self::installed_in(&self.install_dir())
    }

    fn assert_nothing_installed(&self) {
        assert!(
            !self.install_dir().exists(),
            "created {}",
            self.install_dir().display()
        );
        assert!(!self.home().join(".local").exists(), "created ~/.local");
    }

    /// The lines of a plain install of `tag` into the default folder, off the PATH.
    fn installed_lines(&self, tag: &str, target: &str) -> Vec<String> {
        let dir = self.install_dir();
        vec![
            say(&format!("downloading noos {tag} for {target}")),
            say(&format!(
                "installed noos {} to {}/noos",
                &tag[1..],
                dir.display()
            )),
            say(&format!(
                "{} is not on your PATH. Add this line to your shell's startup file, such as \
                 ~/.bashrc or ~/.profile, then open a new terminal:",
                dir.display()
            )),
            "  export PATH=\"$HOME/.local/bin:$PATH\"".to_owned(),
        ]
    }

    fn dry_run_lines(&self, target: &str, version: &str, download: &str) -> Vec<String> {
        vec![
            say("dry run: nothing is downloaded or changed"),
            say(&format!("  target: {target}")),
            say(&format!("  version: {version}")),
            say(&format!("  download: {download}")),
            say(&format!("  install: {}/noos", self.install_dir().display())),
        ]
    }
}

fn latest_download(name: &str) -> String {
    format!("{DOWNLOADS}/{LATEST}/{name}")
}

/// A failure that leaves an installed noos as it was and creates nothing.
fn assert_fails_changing_nothing(setup: impl Fn(&mut Case), args: &[&str], message: &str) {
    let mut case = Case::new();
    setup(&mut case);
    let run = case.run(args);
    run.assert_fails_with(message);
    case.assert_nothing_installed();

    let mut case = Case::new();
    setup(&mut case);
    fs::create_dir_all(case.install_dir()).expect("create the install folder");
    fs::write(case.install_dir().join("noos"), "old").expect("place an old noos");
    let run = case.run(args);
    run.assert_fails_with(message);
    let names: Vec<_> = fs::read_dir(case.install_dir())
        .expect("read the install folder")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    assert_eq!(names, ["noos"], "nothing new in the install folder");
    assert_eq!(
        fs::read_to_string(case.install_dir().join("noos")).expect("read noos"),
        "old",
        "the installed noos is untouched"
    );
    assert!(!case.log().contains("noos status"), "no node was asked");
}

// --- 2. One command, no login ------------------------------------------------------------------

#[test]
fn install_sh_installs_the_latest_release_with_only_curl() {
    let case = Case::new();
    let run = case.run(&[]);
    run.assert(0, &case.installed_lines(LATEST, TARGET));
    assert_eq!(case.installed(), ("1.2.3".to_owned(), TARGET.to_owned()));
    assert!(!case.log().contains("gh "), "gh never ran");
}

#[test]
fn install_sh_installs_on_every_supported_platform() {
    for (os, arch, target) in PLATFORMS {
        let mut case = Case::new();
        case.platform(os, arch);
        let run = case.run(&[]);
        assert_eq!(run.code, Some(0), "{os} {arch}: {}", run.stderr);
        assert_eq!(
            run.lines()[0],
            say(&format!("downloading noos {LATEST} for {target}"))
        );
        assert_eq!(case.installed(), ("1.2.3".to_owned(), target.to_owned()));
    }
}

#[test]
fn install_sh_installs_the_release_named_by_noos_version() {
    let mut case = Case::new();
    case.env("NOOS_VERSION", OLDER);
    let run = case.run(&[]);
    run.assert(0, &case.installed_lines(OLDER, TARGET));
    assert_eq!(case.installed(), ("1.0.0".to_owned(), TARGET.to_owned()));
}

// --- 3. Never gh, never GITHUB_TOKEN -------------------------------------------------------------

#[test]
fn install_sh_behaves_the_same_whatever_gh_and_github_token_are() {
    for args in [&[][..], &["--dry-run"][..]] {
        let mut runs = Vec::new();
        for gh in [None, Some(true), Some(false)] {
            for token in [false, true] {
                let mut case = Case::new();
                if let Some(logged_in) = gh {
                    case.with_gh(logged_in);
                }
                if token {
                    case.env("GITHUB_TOKEN", TOKEN);
                }
                let run = case.run(args);
                let log = case.log();
                assert!(!log.contains("gh "), "gh ran ({gh:?}, {token}):\n{log}");
                assert!(!log.contains(TOKEN), "the token was sent:\n{log}");
                assert!(!run.stderr.contains(TOKEN), "the token was printed");
                let root = case.root().display().to_string();
                runs.push((run.code, run.stderr.replace(&root, "<case>"), case.urls()));
            }
        }
        assert_eq!(runs[0].0, Some(0), "{}", runs[0].1);
        for run in &runs[1..] {
            assert_eq!(run, &runs[0], "with gh or GITHUB_TOKEN");
        }
    }
}

#[test]
fn install_sh_ignores_github_token_when_github_refuses() {
    let mut case = Case::new();
    case.with_gh(true).env("GITHUB_TOKEN", TOKEN);
    case.status(&format!("{API}/latest"), 403);
    let run = case.run(&[]);
    run.assert_fails_with("could not find the latest release of redrossa/noos");
    assert!(!case.log().contains(TOKEN), "the token was sent");
    assert!(!case.log().contains("gh "), "gh ran");
}

// --- 4. The download URLs --------------------------------------------------------------------------

#[test]
fn install_sh_downloads_both_assets_from_the_release_download_url() {
    for (tag, version) in [(LATEST, None), (OLDER, Some(OLDER))] {
        let mut case = Case::new();
        if let Some(version) = version {
            case.env("NOOS_VERSION", version);
        }
        let run = case.run(&[]);
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        let urls = case.urls();
        let downloads: Vec<_> = urls
            .iter()
            .filter(|url| url.starts_with("https://github.com/"))
            .cloned()
            .collect();
        assert_eq!(
            downloads,
            [
                format!("{DOWNLOADS}/{tag}/{ARCHIVE}"),
                format!("{DOWNLOADS}/{tag}/{SHA}")
            ]
        );
        assert_eq!(urls.len(), 3, "one lookup and two downloads: {urls:?}");
    }
}

// --- 5. Order ----------------------------------------------------------------------------------------

#[test]
fn install_sh_checks_its_arguments_first() {
    let mut case = Case::new();
    case.env("NOOS_VERSION", "1.2")
        .unset("HOME")
        .platform("FreeBSD", "amd64");
    case.without("curl");
    case.run(&["--bogus"])
        .assert(1, &[error("unknown argument: --bogus (see --help)")]);
}

#[test]
fn install_sh_checks_noos_version_before_the_install_folder() {
    let mut case = Case::new();
    case.env("NOOS_VERSION", "1.2")
        .unset("HOME")
        .platform("FreeBSD", "amd64");
    case.without("curl");
    case.run(&[]).assert(
        1,
        &[error(
            "NOOS_VERSION is '1.2'; it takes a release tag such as v1.2.3",
        )],
    );
}

#[test]
fn install_sh_checks_the_install_folder_before_the_platform() {
    let mut case = Case::new();
    case.unset("HOME").platform("FreeBSD", "amd64");
    case.without("curl");
    case.run(&[])
        .assert(1, &[error("HOME is not set; set NOOS_INSTALL_DIR")]);
}

#[test]
fn install_sh_checks_the_platform_before_curl() {
    let mut case = Case::new();
    case.platform("FreeBSD", "amd64");
    case.without("curl");
    let run = case.run(&[]);
    run.assert_fails_with(
        "unsupported platform: FreeBSD amd64. Releases are built for Linux on x86_64 and \
         aarch64, and macOS on arm64 and x86_64.",
    );
    assert_eq!(run.lines().len(), 1);
}

#[test]
fn install_sh_checks_curl_before_the_lookup() {
    let mut case = Case::new();
    case.without("curl");
    case.env("STUB_OFFLINE", "1");
    let run = case.run(&[]);
    run.assert(1, &[error("needs curl to download noos")]);
}

#[test]
fn install_sh_checks_the_archive_asset_before_its_checksum() {
    let case = Case::new();
    case.drop_asset(&format!("{API}/latest"), ARCHIVE);
    case.drop_asset(&format!("{API}/latest"), SHA);
    case.run(&[]).assert(
        1,
        &[error(&format!(
            "release {LATEST} of redrossa/noos has no {ARCHIVE}"
        ))],
    );
    assert!(
        case.urls().iter().all(|url| url.starts_with(API)),
        "nothing downloaded: {:?}",
        case.urls()
    );
}

#[test]
fn install_sh_dry_run_looks_up_the_release_and_its_assets() {
    let case = Case::new();
    case.drop_asset(&format!("{API}/latest"), SHA);
    case.run(&["--dry-run"]).assert(
        1,
        &[error(&format!(
            "release {LATEST} of redrossa/noos has no {SHA}"
        ))],
    );

    let mut case = Case::new();
    case.env("STUB_OFFLINE", "1");
    case.run(&["--dry-run"]).assert(
        1,
        &[error("could not find the latest release of redrossa/noos")],
    );

    let case = Case::new();
    case.without("curl");
    case.run(&["--dry-run"])
        .assert(1, &[error("needs curl to download noos")]);
}

#[test]
fn install_sh_with_a_test_archive_needs_no_curl_or_lookup() {
    let mut case = Case::new();
    case.without("curl");
    let archive = case.web(&latest_download(ARCHIVE));
    case.env("NOOS_TEST_ARCHIVE", &archive);
    let run = case.run(&[]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(case.installed(), ("1.2.3".to_owned(), TARGET.to_owned()));
}

// --- 6. Failures that change nothing ---------------------------------------------------------------

#[test]
fn install_sh_without_curl_fails_changing_nothing() {
    assert_fails_changing_nothing(
        |case| case.without("curl"),
        &[],
        "needs curl to download noos",
    );
}

#[test]
fn install_sh_offline_fails_to_find_the_latest_release() {
    assert_fails_changing_nothing(
        |case| {
            case.env("STUB_OFFLINE", "1");
        },
        &[],
        "could not find the latest release of redrossa/noos",
    );
}

#[test]
fn install_sh_refused_by_github_fails_to_find_the_latest_release() {
    for status in [403, 429, 500, 404] {
        assert_fails_changing_nothing(
            |case| case.status(&format!("{API}/latest"), status),
            &[],
            "could not find the latest release of redrossa/noos",
        );
    }
}

#[test]
fn install_sh_with_an_unreadable_answer_fails_to_find_the_latest_release() {
    assert_fails_changing_nothing(
        |case| case.edit(&format!("{API}/latest"), |_| "<html>busy</html>".to_owned()),
        &[],
        "could not find the latest release of redrossa/noos",
    );
}

#[test]
fn install_sh_offline_fails_to_look_up_noos_version() {
    assert_fails_changing_nothing(
        |case| {
            case.env("NOOS_VERSION", OLDER).env("STUB_OFFLINE", "1");
        },
        &[],
        "could not look up release v1.0.0 of redrossa/noos",
    );
}

#[test]
fn install_sh_refused_by_github_fails_to_look_up_noos_version() {
    for status in [403, 429, 500] {
        assert_fails_changing_nothing(
            |case| {
                case.env("NOOS_VERSION", OLDER);
                case.status(&format!("{API}/tags/{OLDER}"), status);
            },
            &[],
            "could not look up release v1.0.0 of redrossa/noos",
        );
    }
}

#[test]
fn install_sh_with_an_unreadable_answer_fails_to_look_up_noos_version() {
    assert_fails_changing_nothing(
        |case| {
            case.env("NOOS_VERSION", OLDER);
            case.edit(&format!("{API}/tags/{OLDER}"), |_| "{}".to_owned());
        },
        &[],
        "could not look up release v1.0.0 of redrossa/noos",
    );
}

#[test]
fn install_sh_with_noos_version_of_no_release_fails() {
    assert_fails_changing_nothing(
        |case| {
            case.env("NOOS_VERSION", "v9.9.9");
        },
        &[],
        "release v9.9.9 of redrossa/noos does not exist",
    );
}

#[test]
fn install_sh_with_a_release_missing_an_asset_fails() {
    for name in [ARCHIVE, SHA] {
        assert_fails_changing_nothing(
            |case| case.drop_asset(&format!("{API}/latest"), name),
            &[],
            &format!("release {LATEST} of redrossa/noos has no {name}"),
        );
    }
    // The release's body names the archive too, which is not an asset.
    assert_fails_changing_nothing(
        |case| {
            case.env("NOOS_VERSION", OLDER);
            case.drop_asset(&format!("{API}/tags/{OLDER}"), ARCHIVE);
        },
        &[],
        &format!("release {OLDER} of redrossa/noos has no {ARCHIVE}"),
    );
}

#[test]
fn install_sh_failing_to_download_an_asset_fails() {
    for name in [ARCHIVE, SHA] {
        for status in [404, 500] {
            assert_fails_changing_nothing(
                |case| case.status(&latest_download(name), status),
                &[],
                &format!("could not download {name} from release {LATEST}"),
            );
        }
    }
}

// --- 7. Dry run --------------------------------------------------------------------------------------

#[test]
fn install_sh_dry_run_prints_the_release_and_changes_nothing() {
    let mut case = Case::new();
    case.env("STUB_NODE", "running");
    let run = case.run(&["--dry-run"]);
    run.assert(
        0,
        &case.dry_run_lines(TARGET, LATEST, &latest_download(ARCHIVE)),
    );
    case.assert_nothing_installed();
    assert!(
        case.urls().iter().all(|url| url.starts_with(API)),
        "nothing downloaded: {:?}",
        case.urls()
    );
    assert!(!case.log().contains("noos "), "no noos ran");
}

#[test]
fn install_sh_dry_run_prints_the_release_named_by_noos_version() {
    for (os, arch, target) in PLATFORMS {
        let mut case = Case::new();
        case.platform(os, arch).env("NOOS_VERSION", OLDER);
        let run = case.run(&["--dry-run"]);
        run.assert(
            0,
            &case.dry_run_lines(
                target,
                OLDER,
                &format!("{DOWNLOADS}/{OLDER}/noos-cli-{target}.tar.xz"),
            ),
        );
        case.assert_nothing_installed();
    }
}

#[test]
fn install_sh_dry_run_of_a_test_archive_prints_its_path() {
    for version in [None, Some(OLDER)] {
        let mut case = Case::new();
        case.without("curl");
        let archive = case.web(&latest_download(ARCHIVE));
        case.env("NOOS_TEST_ARCHIVE", &archive);
        if let Some(version) = version {
            case.env("NOOS_VERSION", version);
        }
        let run = case.run(&["--dry-run"]);
        run.assert(
            0,
            &case.dry_run_lines(TARGET, LOCAL, &archive.display().to_string()),
        );
        case.assert_nothing_installed();
    }
}

// --- 8. Help ----------------------------------------------------------------------------------------

#[test]
fn install_sh_help_describes_the_dry_run_and_no_token() {
    for arg in ["--help", "-h"] {
        let mut case = Case::new();
        case.env("GITHUB_TOKEN", TOKEN);
        let run = case.run(&[arg]);
        assert_eq!(run.stderr, HELP);
        assert_eq!(run.code, Some(0));
        assert!(case.urls().is_empty(), "nothing fetched");
        case.assert_nothing_installed();
    }
}

#[test]
fn install_sh_header_gives_the_readme_command() {
    let script = fs::read_to_string(install_sh()).expect("read install.sh");
    let header: String = script
        .lines()
        .skip(1)
        .take_while(|line| line.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        header.contains(
            "#   curl -fsSL https://raw.githubusercontent.com/redrossa/noos/main/install.sh | sh"
        ),
        "header:\n{header}"
    );
    for word in ["gh ", "GITHUB_TOKEN", "private"] {
        assert!(
            !header.contains(word),
            "the header mentions {word}:\n{header}"
        );
    }
}

// --- 9. Everything else as before -------------------------------------------------------------------

#[test]
fn install_sh_installs_into_noos_install_dir() {
    let mut case = Case::new();
    let dir = case.root().join("opt/noos/bin");
    case.env("NOOS_INSTALL_DIR", &dir);
    let run = case.run(&[]);
    run.assert(
        0,
        &[
            say(&format!("downloading noos {LATEST} for {TARGET}")),
            say(&format!("installed noos 1.2.3 to {}/noos", dir.display())),
            say(&format!(
                "{} is not on your PATH. Add this line to your shell's startup file, such as \
                 ~/.bashrc or ~/.profile, then open a new terminal:",
                dir.display()
            )),
            format!("  export PATH=\"{}:$PATH\"", dir.display()),
        ],
    );
    assert_eq!(
        Case::installed_in(&dir),
        ("1.2.3".to_owned(), TARGET.to_owned())
    );
    assert!(
        !case.home().join(".local").exists(),
        "also wrote to ~/.local"
    );
}

#[test]
fn install_sh_on_macos_points_at_zshrc() {
    let mut case = Case::new();
    case.platform("Darwin", "arm64");
    let run = case.run(&[]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        run.lines()[2],
        say(&format!(
            "{} is not on your PATH. Add this line to ~/.zshrc, then open a new terminal:",
            case.install_dir().display()
        ))
    );
}

#[test]
fn install_sh_refuses_a_checksum_mismatch() {
    let case = Case::new();
    let zeros = "0".repeat(64);
    fs::write(
        case.web(&latest_download(SHA)),
        format!("{zeros} *{ARCHIVE}\n"),
    )
    .expect("write a wrong checksum");
    let run = case.run(&[]);
    let lines = run.lines();
    assert_eq!(lines.len(), 2, "{}", run.stderr);
    assert!(
        lines[1].starts_with(&error(&format!(
            "checksum mismatch for {ARCHIVE}: expected {zeros}, got "
        ))),
        "{}",
        run.stderr
    );
    assert!(lines[1].ends_with(". Nothing was installed."));
    assert_eq!(run.code, Some(1));
    case.assert_nothing_installed();
}

#[test]
fn install_sh_restarts_a_running_node() {
    let mut case = Case::new();
    case.env("STUB_NODE", "running");
    let run = case.run(&[]);
    let mut lines = case.installed_lines(LATEST, TARGET);
    lines.push(say("restarted the running node on noos 1.2.3"));
    run.assert(0, &lines);
    let runs: Vec<_> = case
        .log()
        .lines()
        .filter(|line| line.starts_with("noos "))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        runs,
        ["noos --version", "noos status", "noos stop", "noos start"]
    );
}

#[test]
fn install_sh_test_archive_must_match_the_platform() {
    let mut case = Case::new();
    let archive = case.web(&latest_download("noos-cli-aarch64-apple-darwin.tar.xz"));
    case.env("NOOS_TEST_ARCHIVE", &archive);
    let run = case.run(&[]);
    run.assert(
        1,
        &[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error(&format!(
                "NOOS_TEST_ARCHIVE is {}, and this machine needs {ARCHIVE}",
                archive.display()
            )),
        ],
    );
    case.assert_nothing_installed();
    assert!(case.urls().is_empty(), "nothing fetched");
}
