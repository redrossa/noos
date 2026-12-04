//! install.ps1 on Windows. See the parent module for how a case runs it.

use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Condvar, Mutex},
};

use noos_node::{Config, NetworkMode, NodeId};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_READ, GetLongPathNameW, GetShortPathNameW,
};

use super::{ZIP, install_ps1, ps_quote};
use crate::common::{node_id, node_running, shutdown_node};

const TARGET: &str = "x86_64-pc-windows-msvc";
const FOLDER: &str = "noos-cli-x86_64-pc-windows-msvc";
const SHA: &str = "noos-cli-x86_64-pc-windows-msvc.zip.sha256";
const API: &str = "https://api.github.com/repos/redrossa/noos/releases";
const DOWNLOADS: &str = "https://github.com/redrossa/noos/releases/download";
const LOCAL: &str = "(from the local archive)";

/// The version of the noos.exe cargo built.
const REAL: &str = env!("CARGO_PKG_VERSION");
/// The stub noos an install replaces, and the one a case installs.
const OLD: &str = "0.0.1";
const NEW: &str = "9.8.7";

/// A user PATH like a new account's, which a case expects to find as it was.
const USER_PATH: &str = r"%USERPROFILE%\AppData\Local\Microsoft\WindowsApps;";
const MACHINE_PATH: &str = r"%SystemRoot%\system32;%SystemRoot%;%SystemRoot%\System32\Wbem";

fn say(message: &str) -> String {
    format!("noos-install: {message}")
}

fn error(message: &str) -> String {
    format!("noos-install: error: {message}")
}

// --- PowerShell -------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shell {
    /// Windows PowerShell 5.1, which every Windows PC has.
    Desktop,
    /// Its 32-bit build, which a 64-bit Windows also has.
    Desktop32,
    /// PowerShell 7.
    Core,
}

/// The two PowerShells a node owner may paste the command into.
const SHELLS: [Shell; 2] = [Shell::Desktop, Shell::Core];

impl Shell {
    fn program(self) -> PathBuf {
        match self {
            Shell::Desktop => "powershell.exe".into(),
            Shell::Desktop32 => {
                PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot is set"))
                    .join(r"SysWOW64\WindowsPowerShell\v1.0\powershell.exe")
            }
            Shell::Core => "pwsh.exe".into(),
        }
    }
}

/// `script` as `-EncodedCommand` takes it: base64 of its UTF-16 code units, which keeps every
/// quote and newline as it is.
fn encoded(script: &str) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, byte)| n | u32::from(*byte) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// One of the few turns the installer runs share.
///
/// A run starts PowerShell, which takes a second or two of CPU, and dozens of cases at once
/// slowed the tests beside them that time how long a command takes, such as `noos start`
/// returning within five seconds. So only a few run at a time.
struct Turn;

/// How many installer runs, and the tests' own PowerShell setup, may go at once.
const TURNS: usize = 2;

static RUNNING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

impl Turn {
    fn take() -> Self {
        let (count, freed) = &RUNNING;
        let mut running = count
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while *running >= TURNS {
            running = freed
                .wait(running)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        *running += 1;
        Turn
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let (count, freed) = &RUNNING;
        *count
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) -= 1;
        freed.notify_one();
    }
}

/// Runs PowerShell code in Windows PowerShell 5.1, for the tests' own setup.
fn powershell(script: &str, envs: &[(&str, &str)]) -> Output {
    let _turn = Turn::take();
    let output = Command::new("powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
        ])
        .arg(encoded(script))
        .envs(envs.iter().copied())
        .env_remove("PSModulePath")
        .output()
        .expect("run powershell.exe");
    assert!(
        output.status.success(),
        "powershell failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

// --- Fake GitHub and registry ------------------------------------------------------------------

/// What the fake GitHub answers a URL with.
#[derive(Clone, Debug)]
enum Reply {
    /// JSON, for `Invoke-RestMethod`.
    Json(serde_json::Value),
    /// A file's bytes, for `Invoke-WebRequest -OutFile`.
    File(PathBuf),
    /// An HTTP error status, such as 404, or 403 when GitHub refuses the request.
    Status(u16),
}

/// The cmdlets a case shadows. Unknown URLs fail as with no network, so nothing reaches the
/// real GitHub, and every call is logged as `<cmdlet> <url> <header names>`.
const SHADOWS: &str = r#"
class NoosTestHttpError : System.Exception {
    [object] $Response
    NoosTestHttpError([int] $Code) : base("Response status code does not indicate success: $Code") {
        $this.Response = [pscustomobject] @{ StatusCode = $Code }
    }
}

function NoosTestReply([string] $Command, [string] $Uri, $Headers) {
    $names = ''
    if ($Headers) { $names = @($Headers.Keys | Sort-Object) -join ',' }
    Add-Content -LiteralPath $NoosTestWebLog -Value "$Command $Uri $names"
    $reply = $NoosTestWeb[$Uri]
    if (-not $reply) { throw [System.Net.WebException]::new("No such host is known. ($Uri)") }
    if ($reply.Kind -eq 'status') { throw [NoosTestHttpError]::new($reply.Code) }
    $reply
}

function Invoke-RestMethod {
    [CmdletBinding()]
    param([Parameter(Position = 0)] [string] $Uri, $Headers, [switch] $UseBasicParsing, $Method)
    $reply = NoosTestReply 'Invoke-RestMethod' $Uri $Headers
    Get-Content -Raw -LiteralPath $reply.Path | ConvertFrom-Json
}

function Invoke-WebRequest {
    [CmdletBinding()]
    param([Parameter(Position = 0)] [string] $Uri, $Headers, [switch] $UseBasicParsing, [string] $OutFile)
    $reply = NoosTestReply 'Invoke-WebRequest' $Uri $Headers
    Copy-Item -LiteralPath $reply.Path -Destination $OutFile
}

function NoosTestKey([string] $Path) {
    if ($Path -eq 'HKCU:\Environment') { return "$NoosTestRegistry\User" }
    if ($Path -eq 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment') {
        return "$NoosTestRegistry\Machine"
    }
    if ($Path -match '\A(HK|Registry::|Microsoft\.PowerShell\.Core\\Registry::)') {
        throw "the test keeps the installer from using $Path"
    }
    $Path
}

function Get-Item {
    [CmdletBinding()]
    param([Parameter(Position = 0)] [string] $Path, [string] $LiteralPath)
    if ($LiteralPath) {
        Microsoft.PowerShell.Management\Get-Item -LiteralPath (NoosTestKey $LiteralPath)
    } else {
        Microsoft.PowerShell.Management\Get-Item -Path (NoosTestKey $Path)
    }
}

function New-Item {
    [CmdletBinding()]
    param([Parameter(Position = 0)] [string] $Path, [string] $ItemType, [switch] $Force, $Value)
    $params = @{ Path = (NoosTestKey $Path); Force = $Force }
    if ($ItemType) { $params.ItemType = $ItemType }
    if ($null -ne $Value) { $params.Value = $Value }
    Microsoft.PowerShell.Management\New-Item @params
}

function Set-ItemProperty {
    [CmdletBinding()]
    param([string] $LiteralPath, [string] $Path, [string] $Name, $Value, [string] $Type)
    if ($NoosTestPathFails) { throw 'Requested registry access is not allowed.' }
    $key = NoosTestKey ($LiteralPath + $Path)
    $params = @{ LiteralPath = $key; Name = $Name; Value = $Value }
    if ($Type) { $params.Type = $Type }
    Microsoft.PowerShell.Management\Set-ItemProperty @params
}
"#;

// --- Fixtures ------------------------------------------------------------------------------------

/// The stub noos.exe: `{VERSION}` is replaced with its version.
///
/// - `--version` prints `noos <version>`.
/// - `status`, `stop` and `start` read and write `running` or `not running` in the file
///   `STUB_NOOS_STATE` names, and print some noise on stderr, and `stop` and `start` on stdout
///   too, which the installer must not show.
/// - A command named in `STUB_NOOS_FAIL` as `<version>:<command>` fails, exiting 1.
/// - Every run appends `<version> <command> <its path> <NOOS_HOME>` to `STUB_NOOS_LOG`.
const STUB_SOURCE: &str = r#"
using System;
using System.IO;

public static class NoosStub {
    public static int Main(string[] args) {
        string version = "{VERSION}";
        string command = args.Length > 0 ? args[0] : "";
        string exe = System.Reflection.Assembly.GetEntryAssembly().Location;
        string log = Environment.GetEnvironmentVariable("STUB_NOOS_LOG");
        if (!String.IsNullOrEmpty(log)) {
            File.AppendAllText(log, version + " " + command + " " + exe + " "
                + Environment.GetEnvironmentVariable("NOOS_HOME") + "\n");
        }
        string fail = " " + (Environment.GetEnvironmentVariable("STUB_NOOS_FAIL") ?? "") + " ";
        if (command != "--version") {
            Console.Error.WriteLine("stub noos " + version + " " + command + " on stderr");
        }
        if (command == "stop" || command == "start") {
            Console.Out.WriteLine("stub noos " + version + " " + command + " on stdout");
        }
        if (fail.Contains(" " + version + ":" + command + " ")) {
            return 1;
        }
        string state = Environment.GetEnvironmentVariable("STUB_NOOS_STATE");
        switch (command) {
            case "--version":
                Console.Out.WriteLine("noos " + version);
                return 0;
            case "status":
                bool running = !String.IsNullOrEmpty(state) && File.Exists(state)
                    && File.ReadAllText(state) == "running";
                Console.Out.WriteLine(running ? "running" : "not running");
                return 0;
            case "stop":
                File.WriteAllText(state, "not running");
                return 0;
            case "start":
                File.WriteAllText(state, "running");
                return 0;
        }
        return 2;
    }
}
"#;

/// Where fixtures are kept between runs: cargo's folder for integration tests' files.
fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("install-ps1")
}

/// A fixture folder named `key`, made by `make` into a folder of its own and renamed into place
/// once whole, so parallel cases and test runs share one. One case makes fixtures at a time.
fn fixture(key: &str, make: impl FnOnce(&Path)) -> PathBuf {
    static MAKING: Mutex<()> = Mutex::new(());
    let _making = MAKING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let done = fixtures().join(key);
    if done.is_dir() {
        return done;
    }
    let partial = fixtures().join(format!("{key}.{}", std::process::id()));
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir_all(&partial).expect("create a fixture folder");
    make(&partial);
    if fs::rename(&partial, &done).is_err() {
        // Another test run made it first.
        let _ = fs::remove_dir_all(&partial);
    }
    assert!(done.is_dir(), "made fixture {key}");
    done
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A short hash of some bytes, to name a fixture after what it holds.
fn short_hash(bytes: &[u8]) -> String {
    sha256_hex(bytes)[..16].to_owned()
}

/// The stub noos.exe of `version`.
fn stub_exe(version: &str) -> PathBuf {
    let source = STUB_SOURCE.replace("{VERSION}", version);
    let folder = fixture(&format!("stub-{}", short_hash(source.as_bytes())), |dir| {
        let out = dir.join("noos.exe");
        powershell(
            "Add-Type -OutputType ConsoleApplication -OutputAssembly $env:STUB_OUT \
             -TypeDefinition $env:STUB_SOURCE",
            &[
                ("STUB_OUT", &out.display().to_string()),
                ("STUB_SOURCE", &source),
            ],
        );
        assert!(out.is_file(), "Add-Type compiled the stub");
    });
    folder.join("noos.exe")
}

/// The noos.exe cargo built.
fn real_exe() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("noos"))
}

/// A zip as the release has, holding `noos-cli-x86_64-pc-windows-msvc\noos.exe` copied from
/// `exe`, made with Windows' own tar, which writes zips. Its `.sha256` is beside it.
fn zip_of(exe: &Path) -> PathBuf {
    let bytes = fs::read(exe).expect("read noos.exe");
    let folder = fixture(&format!("zip-{}", short_hash(&bytes)), |dir| {
        let staging = dir.join("staging");
        fs::create_dir_all(staging.join(FOLDER)).expect("create the zip's folder");
        fs::copy(exe, staging.join(FOLDER).join("noos.exe")).expect("copy noos.exe");
        make_zip(&staging, FOLDER, &dir.join(ZIP));
        fs::remove_dir_all(&staging).expect("remove the staging folder");
    });
    folder.join(ZIP)
}

/// Zips `name`, a file or folder in `from`, into `zip`, with its `.sha256` beside it.
fn make_zip(from: &Path, name: &str, zip: &Path) {
    let status = Command::new("tar")
        .arg("-a")
        .arg("-cf")
        .arg(zip)
        .arg("-C")
        .arg(from)
        .arg(name)
        .status()
        .expect("run tar");
    assert!(status.success(), "tar made {}", zip.display());
    write_sha256(zip);
}

/// The `.sha256` beside `zip`, as the release has it: `<sha256> *<file>`.
fn write_sha256(zip: &Path) {
    let hash = sha256_hex(&fs::read(zip).expect("read the zip"));
    fs::write(sha_of(zip), format!("{hash} *{ZIP}\n")).expect("write the .sha256");
}

fn sha_of(zip: &Path) -> PathBuf {
    let mut name = zip.as_os_str().to_owned();
    name.push(".sha256");
    PathBuf::from(name)
}

// --- A case's world -------------------------------------------------------------------------------

/// What a run of the installer printed and left.
#[derive(Debug)]
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    /// Asserts it exited `code`, printed exactly `lines` on stderr, and nothing on stdout.
    fn assert(&self, code: i32, lines: &[String]) {
        let expected: String = lines.iter().map(|line| format!("{line}\n")).collect();
        assert_eq!(self.stderr, expected, "stderr");
        assert_eq!(self.stdout, "", "stdout");
        assert_eq!(self.code, Some(code), "exit code");
    }

    fn assert_fails(&self, lines: &[String]) {
        self.assert(1, lines);
    }
}

/// How the installer is started.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    /// `<shell> -File install.ps1`: no shadows, so only for runs that stop before the network
    /// and the PATH.
    File,
    /// The script's text piped to `Invoke-Expression`, as `irm ... | iex` does, in a session
    /// with the shadows.
    Iex,
}

/// One case's PC: a temp folder with the node's `NOOS_HOME`, `LOCALAPPDATA` and the install
/// folder, a fake GitHub, and a fake user and machine PATH.
struct World {
    /// Kept for its removal when the case ends.
    _root: TempDir,
    /// The temp folder's path with no short names in it: GitHub's runners keep temp folders
    /// under C:\Users\RUNNER~1, and PowerShell reports its current folder lengthened, so a
    /// case that works from the current folder expects the long one.
    long_root: PathBuf,
    /// The registry key standing in for the user's and the machine's `Environment` keys.
    registry: String,
    /// The user's and the machine's PATH values, as a run starts and as the last one left them.
    user_path: Option<String>,
    user_kind: Option<String>,
    machine_path: Option<String>,
    web: HashMap<String, Reply>,
    /// Variables set (`Some`) or removed (`None`) on top of the defaults.
    envs: Vec<(String, Option<OsString>)>,
    /// PowerShell run in the session before the installer, and after it.
    before: String,
    after: String,
    /// Whether writing the user's PATH fails.
    path_fails: bool,
}

impl World {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("a temp folder");
        for dir in ["home", "local", "work"] {
            fs::create_dir_all(root.path().join(dir)).expect("create a folder");
        }
        let registry = format!(
            r"HKCU:\Software\noos-test-install-{}-{}",
            std::process::id(),
            short_hash(root.path().as_os_str().as_encoded_bytes())
        );
        let long_root = long_path(root.path());
        Self {
            _root: root,
            long_root,
            registry,
            user_path: Some(USER_PATH.to_owned()),
            user_kind: Some("ExpandString".to_owned()),
            machine_path: Some(MACHINE_PATH.to_owned()),
            web: HashMap::new(),
            envs: Vec::new(),
            before: String::new(),
            after: String::new(),
            path_fails: false,
        }
    }

    fn root(&self) -> &Path {
        &self.long_root
    }

    fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    /// The install folder the cases use: two folders deep, so a run has both to create.
    fn install_dir(&self) -> PathBuf {
        self.root().join(r"install\noos")
    }

    fn exe(&self) -> PathBuf {
        self.install_dir().join("noos.exe")
    }

    fn state_file(&self) -> PathBuf {
        self.root().join("state")
    }

    fn stub_log(&self) -> PathBuf {
        self.root().join("stub.log")
    }

    fn web_log(&self) -> PathBuf {
        self.root().join("web.log")
    }

    fn env(&mut self, key: &str, value: impl Into<OsString>) -> &mut Self {
        self.envs.push((key.to_owned(), Some(value.into())));
        self
    }

    fn env_remove(&mut self, key: &str) -> &mut Self {
        self.envs.push((key.to_owned(), None));
        self
    }

    /// A copy of `zip` and its `.sha256` in this case's folder, as `NOOS_TEST_ARCHIVE`.
    fn archive(&mut self, zip: &Path) -> PathBuf {
        let local = self.root().join("archive").join(ZIP);
        fs::create_dir_all(local.parent().unwrap()).expect("create the archive folder");
        fs::copy(zip, &local).expect("copy the zip");
        fs::copy(sha_of(zip), sha_of(&local)).expect("copy the .sha256");
        self.env("NOOS_TEST_ARCHIVE", &local);
        local
    }

    /// A release on the fake GitHub, with `assets`, each downloading as the file it names.
    fn release(&mut self, tag: &str, latest: bool, assets: &[(&str, &Path)]) {
        let json = json!({
            "tag_name": tag,
            "name": tag,
            "assets": assets.iter().map(|(name, _)| json!({
                "name": name,
                "browser_download_url": format!("{DOWNLOADS}/{tag}/{name}"),
            })).collect::<Vec<_>>(),
        });
        self.web
            .insert(format!("{API}/tags/{tag}"), Reply::Json(json.clone()));
        if latest {
            self.web.insert(format!("{API}/latest"), Reply::Json(json));
        }
        for (name, file) in assets {
            self.web.insert(
                format!("{DOWNLOADS}/{tag}/{name}"),
                Reply::File(file.to_path_buf()),
            );
        }
    }

    /// A release of `zip` with both assets.
    fn release_of(&mut self, tag: &str, latest: bool, zip: &Path) {
        let sha = sha_of(zip);
        self.release(tag, latest, &[(ZIP, zip), (SHA, &sha)]);
    }

    fn reply(&mut self, url: &str, reply: Reply) {
        self.web.insert(url.to_owned(), reply);
    }

    /// `exe` as the noos.exe already at the install path.
    fn place_old(&self, exe: &Path) {
        fs::create_dir_all(self.install_dir()).expect("create the install folder");
        fs::copy(exe, self.exe()).expect("copy the old noos.exe");
    }

    fn set_state(&self, state: &str) {
        fs::write(self.state_file(), state).expect("write the stub's state");
    }

    fn state(&self) -> String {
        fs::read_to_string(self.state_file()).unwrap_or_else(|_| "not running".to_owned())
    }

    /// What the stub logged, as `<version> <command>` lines.
    fn stub_runs(&self) -> Vec<String> {
        fs::read_to_string(self.stub_log())
            .unwrap_or_default()
            .lines()
            .map(|line| line.splitn(3, ' ').take(2).collect::<Vec<_>>().join(" "))
            .collect()
    }

    /// What the fake GitHub was asked, as `<cmdlet> <url> <header names>` lines.
    fn web_calls(&self) -> Vec<String> {
        fs::read_to_string(self.web_log())
            .unwrap_or_default()
            .lines()
            .map(|line| line.trim_end().to_owned())
            .collect()
    }

    /// The session's PowerShell around the installer, in `Iex` mode.
    fn session(&self) -> String {
        // The setup's own progress, such as PowerShell's "Preparing modules for first use", is
        // hidden; the installer runs with the default.
        let mut script = String::from("$ProgressPreference = 'SilentlyContinue'\n");
        let quote = |path: &Path| ps_quote(&path.display().to_string());
        script.push_str(&format!(
            "$NoosTestRegistry = {}\n",
            ps_quote(&self.registry)
        ));
        script.push_str(&format!("$NoosTestWebLog = {}\n", quote(&self.web_log())));
        script.push_str(&format!(
            "$NoosTestPathFails = ${}\n",
            if self.path_fails { "true" } else { "false" }
        ));
        for (name, value) in [("User", &self.user_path), ("Machine", &self.machine_path)] {
            let key = format!("{}\\{name}", self.registry);
            script.push_str(&format!(
                "$null = Microsoft.PowerShell.Management\\New-Item -Path {} -Force\n",
                ps_quote(&key)
            ));
            if let Some(value) = value {
                let kind = if name == "User" {
                    self.user_kind.as_deref().unwrap_or("ExpandString")
                } else {
                    "ExpandString"
                };
                script.push_str(&format!(
                    "$null = New-ItemProperty -Path {} -Name Path -PropertyType {kind} -Value {}\n",
                    ps_quote(&key),
                    ps_quote(value)
                ));
            }
        }
        script.push_str("$NoosTestWeb = @{}\n");
        for (index, (url, reply)) in self.web.iter().enumerate() {
            let entry = match reply {
                Reply::Json(value) => {
                    let file = self.root().join(format!("reply-{index}.json"));
                    fs::write(&file, value.to_string()).expect("write a reply");
                    format!("@{{ Kind = 'json'; Path = {} }}", quote(&file))
                }
                Reply::File(file) => format!("@{{ Kind = 'file'; Path = {} }}", quote(file)),
                Reply::Status(code) => format!("@{{ Kind = 'status'; Code = {code} }}"),
            };
            script.push_str(&format!("$NoosTestWeb[{}] = {entry}\n", ps_quote(url)));
        }
        script.push_str(SHADOWS);
        script.push_str(&self.before);
        script.push_str(&format!(
            "\n$ProgressPreference = 'Continue'\n\
             Get-Content -Raw -LiteralPath {} | Invoke-Expression\n\
             $NoosTestExit = $LASTEXITCODE\n$ProgressPreference = 'SilentlyContinue'\n",
            quote(&install_ps1())
        ));
        script.push_str(&self.after);
        // The user's PATH as the run left it, then the fake keys go.
        script.push_str(&format!(
            r#"
$key = Microsoft.PowerShell.Management\Get-Item -LiteralPath "$NoosTestRegistry\User"
$value = $key.GetValue('Path', $null, 'DoNotExpandEnvironmentNames')
$kind = 'none'
if ($null -ne $value) {{ $kind = [string] $key.GetValueKind('Path') }}
$key.Close()
[IO.File]::WriteAllText({}, "$kind`n$value")
Microsoft.PowerShell.Management\Remove-Item -LiteralPath $NoosTestRegistry -Recurse -Force
"#,
            quote(&self.root().join("registry.txt"))
        ));
        script
    }

    fn command(&self, shell: Shell, mode: Mode) -> Command {
        let mut command = Command::new(shell.program());
        command.args(["-NoLogo", "-NoProfile", "-NonInteractive"]);
        match mode {
            Mode::File => {
                command
                    .args(["-ExecutionPolicy", "Bypass", "-File"])
                    .arg(install_ps1());
            }
            Mode::Iex => {
                // A script file rather than -EncodedCommand, with which Windows PowerShell
                // prints its own progress on stderr as XML.
                // Its setup is read only once its own progress is hidden: Windows PowerShell
                // prepares modules as it reads it, and says so as progress.
                let setup = self.root().join("setup.ps1");
                fs::write(&setup, self.session()).expect("write the session's script");
                let session = self.root().join("session.ps1");
                fs::write(
                    &session,
                    format!(
                        "$ProgressPreference = 'SilentlyContinue'\n\
                         Import-Module Microsoft.PowerShell.Management, Microsoft.PowerShell.Utility, Microsoft.PowerShell.Security\n\
                         . {}\nexit $NoosTestExit\n",
                        ps_quote(&setup.display().to_string())
                    ),
                )
                .expect("write the session's script");
                command
                    .args(["-ExecutionPolicy", "Bypass", "-File"])
                    .arg(session);
            }
        }
        for key in [
            "NOOS_VERSION",
            "NOOS_DRY_RUN",
            "NOOS_TEST_ARCHIVE",
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "STUB_NOOS_FAIL",
            // PowerShell 7's module folders, which Windows PowerShell started from it would
            // otherwise load modules from.
            "PSModulePath",
        ] {
            command.env_remove(key);
        }
        // The PATH without any other noos, such as the one cargo built, so a case can tell
        // which noos `noos` runs.
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::env::split_paths(&path).filter(|dir| !dir.join("noos.exe").exists()),
        )
        .expect("a PATH");
        command
            .current_dir(self.root().join("work"))
            .env("PATH", path)
            .env("NOOS_HOME", self.home())
            .env("NOOS_NETWORK", "local")
            .env("LOCALAPPDATA", self.root().join("local"))
            .env("NOOS_INSTALL_DIR", self.install_dir())
            .env("STUB_NOOS_STATE", self.state_file())
            .env("STUB_NOOS_LOG", self.stub_log())
            .env("POWERSHELL_UPDATECHECK", "Off")
            .env("POWERSHELL_TELEMETRY_OPTOUT", "1");
        for (key, value) in &self.envs {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        command
    }

    /// Runs the installer as `| iex` does, in `shell`.
    fn run(&mut self, shell: Shell) -> Run {
        self.run_as(shell, Mode::Iex)
    }

    fn run_as(&mut self, shell: Shell, mode: Mode) -> Run {
        let _ = fs::remove_file(self.root().join("registry.txt"));
        let output = {
            let _turn = Turn::take();
            self.command(shell, mode).output().expect("run PowerShell")
        };
        if mode == Mode::Iex {
            let left = fs::read_to_string(self.root().join("registry.txt"))
                .expect("the session wrote down the user's PATH");
            let (kind, value) = left.split_once('\n').expect("a kind and a value");
            if kind == "none" {
                self.user_path = None;
                self.user_kind = None;
            } else {
                self.user_path = Some(value.to_owned());
                self.user_kind = Some(kind.to_owned());
            }
        }
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace("\r\n", "\n");
        Run {
            code: output.status.code(),
            stdout: text(&output.stdout),
            stderr: text(&output.stderr),
        }
    }

    /// The node config of this case's `NOOS_HOME`.
    fn config(&self) -> Config {
        Config {
            network: NetworkMode::LocalOnly,
            ..Config::new(self.home())
        }
    }

    /// Runs `exe` with one argument, in this case's environment.
    fn noos(&self, exe: &Path, arg: &str) -> Output {
        Command::new(exe)
            .arg(arg)
            .env("NOOS_HOME", self.home())
            .env("NOOS_NETWORK", "local")
            .output()
            .expect("run noos.exe")
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // A node a case left running, and the fake registry keys a failed run left.
        let _ = shutdown_node(&self.config());
        let key = self.registry.replace("HKCU:", "HKCU");
        let _ = Command::new("reg").args(["delete", &key, "/f"]).output();
    }
}

/// The lines of an install of `version` from `tag`, into `exe`, with the folder added to the
/// PATH.
fn installed(tag: &str, version: &str, exe: &Path) -> Vec<String> {
    vec![
        say(&format!("downloading noos {tag} for {TARGET}")),
        say(&format!("installed noos {version} to {}", exe.display())),
        say(&format!(
            "added {} to your PATH",
            exe.parent().unwrap().display()
        )),
    ]
}

fn version_of(exe: &Path) -> String {
    let output = Command::new(exe)
        .arg("--version")
        .output()
        .expect("run noos.exe");
    assert!(output.status.success(), "{} --version", exe.display());
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Asserts the run left nothing of its own in the world: no install folder, the PATH as it
/// was, and nothing left in the temp folder it may have used.
fn assert_nothing_installed(world: &World) {
    assert!(
        !world.root().join("install").exists(),
        "no install folder was created"
    );
    assert_eq!(
        world.user_path.as_deref(),
        Some(USER_PATH),
        "the PATH is as it was"
    );
}

/// Runs a failing install in both PowerShells, into a missing install folder, and checks it
/// printed `lines` and changed nothing. With `with_node`, it also runs it over an old stub noos
/// whose node runs, in Windows PowerShell, and checks that noos.exe and the node are as they
/// were and that it was not stopped.
fn assert_fails_changing_nothing(setup: impl Fn(&mut World), lines: &[String], with_node: bool) {
    for shell in SHELLS {
        let mut world = World::new();
        setup(&mut world);
        world.run(shell).assert_fails(lines);
        assert_nothing_installed(&world);
    }
    if with_node {
        let mut world = World::new();
        world.place_old(&stub_exe(OLD));
        world.set_state("running");
        setup(&mut world);
        world.run(Shell::Desktop).assert_fails(lines);
        assert_old_node_untouched(&world);
    }
}

/// Asserts the old stub is still the noos.exe at the install path, alone there, still running,
/// and was never stopped or started.
fn assert_old_node_untouched(world: &World) {
    assert_eq!(
        fs::read(world.exe()).expect("read noos.exe"),
        fs::read(stub_exe(OLD)).expect("read the old stub"),
        "noos.exe is the old one"
    );
    let names: Vec<_> = fs::read_dir(world.install_dir())
        .expect("read the install folder")
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["noos.exe"], "nothing else is in the install folder");
    assert_eq!(world.state(), "running", "the node keeps running");
    let runs = world.stub_runs();
    assert!(
        !runs
            .iter()
            .any(|run| run.ends_with(" stop") || run.ends_with(" start")),
        "the node was never stopped or started: {runs:?}"
    );
    assert_eq!(
        world.user_path.as_deref(),
        Some(USER_PATH),
        "the PATH is as it was"
    );
}

/// A node started from `exe` in the world's `NOOS_HOME`, and its ID.
fn start_node(world: &World, exe: &Path) -> NodeId {
    let output = world.noos(exe, "start");
    assert!(
        output.status.success(),
        "start a node: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    node_id(&world.config())
}

fn status(world: &World, exe: &Path) -> String {
    String::from_utf8_lossy(&world.noos(exe, "status").stdout)
        .trim()
        .to_owned()
}

// --- Criterion 1: one command, from the latest release, with no login, token or admin ---------

#[test]
fn install_downloads_the_latest_release_without_a_token() {
    for shell in SHELLS {
        let mut world = World::new();
        let zip = zip_of(&stub_exe(NEW));
        world.release_of("v9.8.7", true, &zip);
        // A token in the environment is not used.
        world.env("GITHUB_TOKEN", "github_pat_never_sent");

        world
            .run(shell)
            .assert(0, &installed("v9.8.7", NEW, &world.exe()));

        assert_eq!(version_of(&world.exe()), format!("noos {NEW}"));
        assert_eq!(
            world.web_calls(),
            [
                format!("Invoke-RestMethod {API}/latest Accept,X-GitHub-Api-Version"),
                format!("Invoke-WebRequest {DOWNLOADS}/v9.8.7/{ZIP}"),
                format!("Invoke-WebRequest {DOWNLOADS}/v9.8.7/{SHA}"),
            ],
            "GitHub's API and downloads, with no Authorization header"
        );
    }
}

#[test]
fn install_ps1_needs_no_administrator() {
    // Everything it writes is the user's own: the install folder under LOCALAPPDATA and the
    // user's PATH. It never asks to run elevated, which a standard user can't grant.
    let script = fs::read_to_string(install_ps1()).expect("read install.ps1");
    for elevated in [
        "RunAs",
        "#Requires",
        "'Machine'",
        "-LiteralPath $MachineKey -Name",
    ] {
        assert!(!script.contains(elevated), "install.ps1 has {elevated:?}");
    }
}

// --- Criterion 2: the x86_64 zip on x64 and ARM64, from 64-bit and 32-bit PowerShell ---------

#[test]
fn install_downloads_the_x86_64_zip_on_arm64() {
    for shell in SHELLS {
        let mut world = World::new();
        let zip = zip_of(&stub_exe(NEW));
        world.release_of("v9.8.7", true, &zip);
        world.env("PROCESSOR_ARCHITECTURE", "ARM64");

        world
            .run(shell)
            .assert(0, &installed("v9.8.7", NEW, &world.exe()));
        assert!(
            world
                .web_calls()
                .contains(&format!("Invoke-WebRequest {DOWNLOADS}/v9.8.7/{ZIP}")),
            "the x86_64 zip"
        );
    }
}

#[test]
fn install_downloads_the_x86_64_zip_from_32_bit_powershell() {
    let mut world = World::new();
    let zip = zip_of(&stub_exe(NEW));
    world.release_of("v9.8.7", true, &zip);

    world
        .run(Shell::Desktop32)
        .assert(0, &installed("v9.8.7", NEW, &world.exe()));
    assert_eq!(version_of(&world.exe()), format!("noos {NEW}"));
    assert!(
        world
            .web_calls()
            .contains(&format!("Invoke-WebRequest {DOWNLOADS}/v9.8.7/{SHA}")),
        "the x86_64 zip's .sha256"
    );
}

#[test]
fn dry_run_targets_x86_64_on_x64_arm64_and_32_bit_powershell() {
    for (shell, arch) in [
        (Shell::Desktop, "AMD64"),
        (Shell::Core, "ARM64"),
        (Shell::Desktop32, "x86"),
    ] {
        let mut world = World::new();
        let zip = zip_of(&stub_exe(NEW));
        world.release_of("v9.8.7", true, &zip);
        world.env("NOOS_DRY_RUN", "1");
        if shell != Shell::Desktop32 {
            world.env("PROCESSOR_ARCHITECTURE", arch);
        }
        world.run(shell).assert(
            0,
            &[
                say("dry run: nothing is downloaded or changed"),
                say(&format!("  target: {TARGET}")),
                say("  version: v9.8.7"),
                say(&format!("  download: {DOWNLOADS}/v9.8.7/{ZIP}")),
                say(&format!("  install: {}", world.exe().display())),
            ],
        );
    }
}

// --- Criterion 3: where noos.exe goes ------------------------------------------------------------

#[test]
fn install_goes_to_localappdata_programs_noos_by_default() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        world.env_remove("NOOS_INSTALL_DIR");
        let exe = world.root().join(r"local\Programs\noos\noos.exe");

        world.run(shell).assert(0, &installed(LOCAL, NEW, &exe));
        assert_eq!(version_of(&exe), format!("noos {NEW}"));
    }
}

#[test]
fn install_goes_to_noos_install_dir_creating_it() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        assert!(!world.root().join("install").exists());

        world
            .run(shell)
            .assert(0, &installed(LOCAL, NEW, &world.exe()));
        assert_eq!(version_of(&world.exe()), format!("noos {NEW}"));
        let names: Vec<_> = fs::read_dir(world.install_dir())
            .expect("read the install folder")
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["noos.exe"], "only noos.exe is installed");
    }
}

#[test]
fn empty_noos_install_dir_is_unset() {
    let mut world = World::new();
    world.archive(&zip_of(&stub_exe(NEW)));
    world.env("NOOS_INSTALL_DIR", "");
    let exe = world.root().join(r"local\Programs\noos\noos.exe");
    world
        .run(Shell::Desktop)
        .assert(0, &installed(LOCAL, NEW, &exe));
}

// --- Criterion 4: NOOS_TEST_ARCHIVE --------------------------------------------------------------

#[test]
fn test_archive_installs_the_local_zip_with_its_version() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&real_exe()));
        // Ignored: the local archive is what's installed.
        world.env("NOOS_VERSION", "v1.2.3");

        world
            .run(shell)
            .assert(0, &installed(LOCAL, REAL, &world.exe()));
        assert_eq!(version_of(&world.exe()), format!("noos {REAL}"));
        assert_eq!(
            world.web_calls(),
            Vec::<String>::new(),
            "no release is looked up"
        );
    }
}

#[test]
fn test_archive_dry_run_reads_from_the_local_archive() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        world.env("NOOS_DRY_RUN", "1");
        world.run_as(shell, Mode::File).assert(
            0,
            &[
                say("dry run: nothing is downloaded or changed"),
                say(&format!("  target: {TARGET}")),
                say(&format!("  version: {LOCAL}")),
                say(&format!("  download: {DOWNLOADS}/{LOCAL}/{ZIP}")),
                say(&format!("  install: {}", world.exe().display())),
            ],
        );
        assert_nothing_installed(&world);
    }
}

#[test]
fn test_archive_with_another_name_fails() {
    for value in [
        r"C:\downloads\noos.zip",
        "noos-cli-x86_64-unknown-linux-musl.tar.xz",
    ] {
        assert_fails_changing_nothing(
            |world| {
                world.env("NOOS_TEST_ARCHIVE", value);
            },
            &[error(&format!(
                "NOOS_TEST_ARCHIVE is '{value}'; it takes a path to {ZIP}"
            ))],
            false,
        );
    }
}

#[test]
fn test_archive_without_its_zip_fails() {
    let missing = r"..\missing\noos-cli-x86_64-pc-windows-msvc.zip";
    assert_fails_changing_nothing(
        |world| {
            world.env("NOOS_TEST_ARCHIVE", missing);
        },
        &[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error(&format!("could not read {missing}")),
        ],
        true,
    );
}

#[test]
fn test_archive_without_its_sha256_fails() {
    for shell in SHELLS {
        let mut world = World::new();
        let local = world.archive(&zip_of(&stub_exe(NEW)));
        fs::remove_file(sha_of(&local)).expect("remove the .sha256");
        world.run(shell).assert_fails(&[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error(&format!("could not read {}", sha_of(&local).display())),
        ]);
        assert_nothing_installed(&world);
    }
}

// --- Criterion 5: stderr only, exit codes, and | iex ----------------------------------------------

#[test]
fn file_run_exits_0_on_success_and_1_on_failure() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        world.env("NOOS_DRY_RUN", "1");
        let run = world.run_as(shell, Mode::File);
        assert_eq!(run.code, Some(0), "{run:?}");
        assert_eq!(run.stdout, "");

        world.env("NOOS_DRY_RUN", "yes");
        world
            .run_as(shell, Mode::File)
            .assert_fails(&[error("NOOS_DRY_RUN is 'yes'; set it to 1 for a dry run")]);

        // A failure past the first step, once files are in play.
        let mut world = World::new();
        let local = world.archive(&zip_of(&stub_exe(NEW)));
        fs::write(sha_of(&local), "not a hash\n").expect("write a bad .sha256");
        world.run_as(shell, Mode::File).assert_fails(&[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error(&format!("{SHA} holds no sha256")),
        ]);
    }
}

#[test]
fn iex_failure_keeps_the_window_open() {
    for shell in SHELLS {
        let mut world = World::new();
        world.env("NOOS_VERSION", "1.2.3");
        world.after = "[Console]::Out.Write(\"still open, exit code $NoosTestExit\")\n".to_owned();
        let run = world.run(shell);
        assert_eq!(
            run.stderr,
            format!(
                "{}\n",
                error("NOOS_VERSION is '1.2.3'; it takes a release tag such as v1.2.3")
            )
        );
        assert_eq!(run.stdout, "still open, exit code 1");
    }
}

#[test]
fn iex_success_leaves_nothing_behind_in_the_session() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        world.before = "$NoosTestBefore = @(Get-Variable | ForEach-Object Name) + @(Get-ChildItem function: | ForEach-Object Name)\n".to_owned();
        world.after = "$NoosTestAfter = @(Get-Variable | ForEach-Object Name) + @(Get-ChildItem function: | ForEach-Object Name)\n\
            $new = @($NoosTestAfter | Where-Object { $NoosTestBefore -notcontains $_ -and $_ -ne 'NoosTestBefore' -and $_ -ne 'NoosTestExit' -and $_ -ne 'LASTEXITCODE' })\n\
            [Console]::Out.Write(\"left: $($new -join ',')\")\n"
            .to_owned();
        let run = world.run(shell);
        assert_eq!(
            run.stderr,
            installed(LOCAL, NEW, &world.exe()).join("\n") + "\n"
        );
        assert_eq!(
            run.stdout, "left: ",
            "no variables or functions are left in the session"
        );
        assert_eq!(run.code, Some(0));
    }
}

// --- Criterion 6: relative and invalid NOOS_INSTALL_DIR -------------------------------------------

#[test]
fn relative_install_dir_is_relative_to_the_current_directory() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        world.env("NOOS_INSTALL_DIR", r"..\install\.\x\..\noos\");
        let run = world.run(shell);
        run.assert(0, &installed(LOCAL, NEW, &world.exe()));

        // PowerShell's current folder, which | iex runs in, not the process's.
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        world.env("NOOS_INSTALL_DIR", r"noos");
        world.before = format!(
            "Set-Location -LiteralPath {}\n",
            ps_quote(&world.root().join("install").display().to_string())
        );
        fs::create_dir_all(world.root().join("install")).unwrap();
        world
            .run(shell)
            .assert(0, &installed(LOCAL, NEW, &world.exe()));
    }
}

/// `path` with every 8.3 short name in it lengthened, as `RUNNER~1` to `runneradmin`.
fn long_path(path: &Path) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut long = vec![0u16; 1024];
    // SAFETY: a NUL-terminated path and a buffer of the length given.
    let len = unsafe { GetLongPathNameW(wide.as_ptr(), long.as_mut_ptr(), long.len() as u32) };
    assert!(
        len > 0 && (len as usize) < long.len(),
        "the long name of {}",
        path.display()
    );
    PathBuf::from(OsString::from_wide(&long[..len as usize]))
}

/// The 8.3 short name Windows gives `path`, such as `LONGFO~1` for `Long folder`, or `path`
/// itself where the volume makes no short names.
fn short_path(path: &Path) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut short = vec![0u16; 1024];
    // SAFETY: a NUL-terminated path and a buffer of the length given.
    let len = unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), short.len() as u32) };
    assert!(
        len > 0 && (len as usize) < short.len(),
        "the short name of {}",
        path.display()
    );
    PathBuf::from(OsString::from_wide(&short[..len as usize]))
}

#[test]
fn install_dir_with_a_short_name_is_shown_as_given() {
    // A temp folder can be a short name, as on GitHub's runners (C:\Users\RUNNER~1\...).
    // Every PowerShell shows it the same: absolute, with no `.` or `..`, and not lengthened.
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        let long = world.root().join("Long folder name");
        fs::create_dir_all(&long).unwrap();
        let folder = short_path(&long).join("noos");
        world.env("NOOS_INSTALL_DIR", folder.join(r"bin\..\."));
        let exe = folder.join("noos.exe");
        world.run(shell).assert(0, &installed(LOCAL, NEW, &exe));
        assert_eq!(
            world.user_path,
            Some(format!("{USER_PATH}{}", folder.display()))
        );
    }
}

#[test]
fn invalid_install_dir_is_shown_as_given() {
    for shell in SHELLS {
        for given in [r"bad|folder", r"C:\noos<test>\bin"] {
            let mut world = World::new();
            world.archive(&zip_of(&stub_exe(NEW)));
            world.env("NOOS_INSTALL_DIR", given);
            world.env("NOOS_DRY_RUN", "1");
            let run = world.run(shell);
            run.assert(
                0,
                &[
                    say("dry run: nothing is downloaded or changed"),
                    say(&format!("  target: {TARGET}")),
                    say(&format!("  version: {LOCAL}")),
                    say(&format!("  download: {DOWNLOADS}/{LOCAL}/{ZIP}")),
                    say(&format!(r"  install: {given}\noos.exe")),
                ],
            );

            world.env_remove("NOOS_DRY_RUN");
            world.run(shell).assert_fails(&[
                say(&format!("downloading noos {LOCAL} for {TARGET}")),
                error(&format!(r"could not install {given}\noos.exe")),
            ]);
            assert_nothing_installed(&world);
        }
    }
}

// --- Criterion 7: the order of the steps -----------------------------------------------------------

#[test]
fn checks_run_in_order_platform_version_dry_run_archive_folder() {
    let mut world = World::new();
    world
        .env("NOOS_VERSION", "latest")
        .env("NOOS_DRY_RUN", "true")
        .env("NOOS_TEST_ARCHIVE", r"C:\noos.zip")
        .env_remove("NOOS_INSTALL_DIR")
        .env_remove("LOCALAPPDATA");
    let lines = [
        error("NOOS_VERSION is 'latest'; it takes a release tag such as v1.2.3"),
        error("NOOS_DRY_RUN is 'true'; set it to 1 for a dry run"),
        error(
            r"NOOS_TEST_ARCHIVE is 'C:\noos.zip'; it takes a path to noos-cli-x86_64-pc-windows-msvc.zip",
        ),
        error("LOCALAPPDATA is not set; set NOOS_INSTALL_DIR"),
    ];
    for (fixed, line) in ["NOOS_VERSION", "NOOS_DRY_RUN", "NOOS_TEST_ARCHIVE", ""]
        .iter()
        .zip(&lines)
    {
        world
            .run(Shell::Desktop)
            .assert_fails(std::slice::from_ref(line));
        if !fixed.is_empty() {
            world.env_remove(fixed);
        }
    }
    assert_eq!(
        world.web_calls(),
        Vec::<String>::new(),
        "no release was looked up"
    );
}

#[test]
fn release_is_checked_before_a_dry_run() {
    let mut world = World::new();
    let zip = zip_of(&stub_exe(NEW));
    world.release("v0.1.0", true, &[(SHA, &sha_of(&zip))]);
    world.env("NOOS_DRY_RUN", "1");
    world.run(Shell::Core).assert_fails(&[error(&format!(
        "release v0.1.0 of redrossa/noos has no {ZIP}"
    ))]);
    assert_eq!(
        world.web_calls(),
        [format!(
            "Invoke-RestMethod {API}/latest Accept,X-GitHub-Api-Version"
        )],
        "a dry run downloads nothing"
    );
}

#[test]
fn release_zip_is_checked_before_its_sha256() {
    assert_fails_changing_nothing(
        |world| world.release("v0.1.0", true, &[]),
        &[error(&format!(
            "release v0.1.0 of redrossa/noos has no {ZIP}"
        ))],
        true,
    );
}

#[test]
fn zip_is_checked_before_the_install_folder() {
    let mut world = World::new();
    let local = world.archive(&zip_of(&stub_exe(NEW)));
    fs::write(&local, b"changed").expect("change the zip");
    fs::write(world.root().join("install"), b"a file").expect("a file in the way");
    let run = world.run(Shell::Desktop);
    assert!(
        run.stderr.contains("checksum mismatch"),
        "the checksum fails first: {run:?}"
    );
}

#[test]
fn install_folder_is_checked_before_the_node_is_stopped() {
    let mut world = World::new();
    world.place_old(&stub_exe(OLD));
    world.set_state("running");
    world.archive(&zip_of(&stub_exe(NEW)));
    let _denied = DenyWrites::to(&world.install_dir());
    world.run(Shell::Desktop).assert_fails(&[
        say(&format!("downloading noos {LOCAL} for {TARGET}")),
        error(&format!("could not install {}", world.exe().display())),
    ]);
    drop(_denied);
    assert_old_node_untouched(&world);
}

#[test]
fn steps_run_in_order_stop_replace_start_path() {
    let mut world = World::new();
    world.place_old(&stub_exe(OLD));
    world.set_state("running");
    world.archive(&zip_of(&stub_exe(NEW)));
    world.run(Shell::Core).assert(
        0,
        &[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            say(&format!(
                "installed noos {NEW} to {}",
                world.exe().display()
            )),
            say(&format!("restarted the running node on noos {NEW}")),
            say(&format!(
                "added {} to your PATH",
                world.install_dir().display()
            )),
        ],
    );
    assert_eq!(
        world.stub_runs(),
        [
            format!("{NEW} --version"),
            format!("{OLD} status"),
            format!("{OLD} stop"),
            format!("{NEW} start"),
        ]
    );
    assert_eq!(world.state(), "running");
}

// --- Criterion 8: failures that change nothing ---------------------------------------------------

#[test]
fn no_install_folder_without_localappdata_fails() {
    assert_fails_changing_nothing(
        |world| {
            world.archive(&zip_of(&stub_exe(NEW)));
            world
                .env_remove("NOOS_INSTALL_DIR")
                .env_remove("LOCALAPPDATA");
        },
        &[error("LOCALAPPDATA is not set; set NOOS_INSTALL_DIR")],
        false,
    );
}

#[test]
fn bad_noos_version_fails() {
    for value in ["1.2.3", "v1.2", "v1.2.3-rc.1", "V1.2.3", "latest"] {
        assert_fails_changing_nothing(
            |world| {
                world.env("NOOS_VERSION", value);
            },
            &[error(&format!(
                "NOOS_VERSION is '{value}'; it takes a release tag such as v1.2.3"
            ))],
            value == "latest",
        );
    }
}

#[test]
fn bad_noos_dry_run_fails() {
    for value in ["0", "true", " 1"] {
        assert_fails_changing_nothing(
            |world| {
                world.env("NOOS_DRY_RUN", value);
            },
            &[error(&format!(
                "NOOS_DRY_RUN is '{value}'; set it to 1 for a dry run"
            ))],
            value == "0",
        );
    }
}

#[test]
fn latest_release_lookup_failure_fails() {
    // No network, and GitHub refusing the request, as it does past its rate limit.
    for reply in [None, Some(Reply::Status(403)), Some(Reply::Status(404))] {
        assert_fails_changing_nothing(
            |world| {
                if let Some(reply) = &reply {
                    world.reply(&format!("{API}/latest"), reply.clone());
                }
            },
            &[error("could not find the latest release of redrossa/noos")],
            reply.is_none(),
        );
    }
}

#[test]
fn version_lookup_failure_fails() {
    for reply in [None, Some(Reply::Status(403)), Some(Reply::Status(500))] {
        assert_fails_changing_nothing(
            |world| {
                world.env("NOOS_VERSION", "v1.2.3");
                if let Some(reply) = &reply {
                    world.reply(&format!("{API}/tags/v1.2.3"), reply.clone());
                }
            },
            &[error("could not look up release v1.2.3 of redrossa/noos")],
            reply.is_none(),
        );
    }
}

#[test]
fn missing_release_fails() {
    assert_fails_changing_nothing(
        |world| {
            world.env("NOOS_VERSION", "v9.9.9");
            world.reply(&format!("{API}/tags/v9.9.9"), Reply::Status(404));
        },
        &[error("release v9.9.9 of redrossa/noos does not exist")],
        true,
    );
}

#[test]
fn release_without_an_asset_fails() {
    let zip = zip_of(&stub_exe(NEW));
    for (assets, missing) in [
        (vec![(SHA, sha_of(&zip))], ZIP),
        (vec![(ZIP, zip.clone())], SHA),
    ] {
        assert_fails_changing_nothing(
            |world| {
                let assets: Vec<_> = assets.iter().map(|(n, p)| (*n, p.as_path())).collect();
                world.release("v0.1.0", true, &assets);
            },
            &[error(&format!(
                "release v0.1.0 of redrossa/noos has no {missing}"
            ))],
            missing == SHA,
        );
    }
}

#[test]
fn download_failure_fails() {
    let zip = zip_of(&stub_exe(NEW));
    for (failing, reply) in [(ZIP, Reply::Status(500)), (SHA, Reply::Status(404))] {
        assert_fails_changing_nothing(
            |world| {
                world.release_of("v9.8.7", true, &zip);
                world.reply(&format!("{DOWNLOADS}/v9.8.7/{failing}"), reply.clone());
            },
            &[
                say(&format!("downloading noos v9.8.7 for {TARGET}")),
                error(&format!("could not download {failing} from release v9.8.7")),
            ],
            failing == ZIP,
        );
    }
}

#[test]
fn sha256_file_without_a_hash_fails() {
    for text in [
        "",
        "not a hash\n",
        &"a".repeat(63),
        &format!("{} *{ZIP}\n", "g".repeat(64)),
    ] {
        assert_fails_changing_nothing(
            |world| {
                let local = world.archive(&zip_of(&stub_exe(NEW)));
                fs::write(sha_of(&local), text).expect("write the .sha256");
            },
            &[
                say(&format!("downloading noos {LOCAL} for {TARGET}")),
                error(&format!("{SHA} holds no sha256")),
            ],
            text.is_empty(),
        );
    }
}

#[test]
fn checksum_mismatch_fails() {
    let zip = zip_of(&stub_exe(NEW));
    let actual = sha256_hex(&fs::read(&zip).unwrap());
    let expected = "ABCDEF".repeat(10) + "0123";
    assert_fails_changing_nothing(
        |world| {
            let local = world.archive(&zip);
            fs::write(sha_of(&local), format!("{expected}  {ZIP}\n")).unwrap();
        },
        &[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error(&format!(
                "checksum mismatch for {ZIP}: expected {expected}, got {actual}. Nothing was installed."
            )),
        ],
        true,
    );
}

#[test]
fn checksum_matches_ignoring_case_and_what_follows_it() {
    let mut world = World::new();
    let zip = zip_of(&stub_exe(NEW));
    let local = world.archive(&zip);
    let hash = sha256_hex(&fs::read(&zip).unwrap()).to_uppercase();
    fs::write(sha_of(&local), hash).unwrap();
    world
        .run(Shell::Desktop)
        .assert(0, &installed(LOCAL, NEW, &world.exe()));
}

/// A zip of its own, made from files in a staging folder, as a case's NOOS_TEST_ARCHIVE.
fn custom_archive(world: &mut World, files: &[(&str, &[u8])]) {
    let staging = world.root().join("staging");
    for (path, bytes) in files {
        let file = staging.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    }
    let zip = world.root().join("made").join(ZIP);
    fs::create_dir_all(zip.parent().unwrap()).unwrap();
    let top = files[0].0.split('/').next().unwrap();
    make_zip(&staging, top, &zip);
    world.archive(&zip);
}

#[test]
fn zip_that_cannot_be_unpacked_fails() {
    assert_fails_changing_nothing(
        |world| {
            let zip = world.root().join("made").join(ZIP);
            fs::create_dir_all(zip.parent().unwrap()).unwrap();
            fs::write(&zip, b"PK\x03\x04 but not a zip").unwrap();
            write_sha256(&zip);
            world.archive(&zip);
        },
        &[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error(&format!("could not unpack {ZIP}")),
        ],
        true,
    );
}

#[test]
fn zip_without_noos_exe_fails() {
    for files in [
        vec![(format!("{FOLDER}/README.md"), b"readme".to_vec())],
        vec![("noos.exe".to_owned(), fs::read(stub_exe(NEW)).unwrap())],
    ] {
        assert_fails_changing_nothing(
            |world| {
                let files: Vec<_> = files
                    .iter()
                    .map(|(p, b)| (p.as_str(), b.as_slice()))
                    .collect();
                custom_archive(world, &files);
            },
            &[
                say(&format!("downloading noos {LOCAL} for {TARGET}")),
                error(&format!(r"{ZIP} holds no {FOLDER}\noos.exe")),
            ],
            false,
        );
    }
}

#[test]
fn noos_that_does_not_run_fails() {
    let path = format!("{FOLDER}/noos.exe");
    // Not a program, and a program whose --version fails.
    assert_fails_changing_nothing(
        |world| custom_archive(world, &[(&path, b"MZ not a program")]),
        &[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error("the downloaded noos does not run on this machine"),
        ],
        true,
    );
    assert_fails_changing_nothing(
        |world| {
            world.archive(&zip_of(&stub_exe(NEW)));
            world.env("STUB_NOOS_FAIL", format!("{NEW}:--version"));
        },
        &[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error("the downloaded noos does not run on this machine"),
        ],
        false,
    );
}

#[test]
fn install_folder_that_is_a_file_fails() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        fs::write(world.root().join("install"), b"a file").unwrap();
        world.run(shell).assert_fails(&[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error(&format!("could not install {}", world.exe().display())),
        ]);
        assert_eq!(fs::read(world.root().join("install")).unwrap(), b"a file");
        assert_eq!(world.user_path.as_deref(), Some(USER_PATH));
    }
}

#[test]
fn install_folder_that_cannot_be_written_fails() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        fs::create_dir_all(world.root().join("install")).unwrap();
        let denied = DenyWrites::to(&world.root().join("install"));
        world.run(shell).assert_fails(&[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error(&format!("could not install {}", world.exe().display())),
        ]);
        drop(denied);
        assert!(!world.install_dir().exists(), "nothing was created");
        assert_eq!(world.user_path.as_deref(), Some(USER_PATH));
    }
}

#[test]
fn running_node_that_cannot_be_stopped_fails() {
    let mut world = World::new();
    world.place_old(&stub_exe(OLD));
    world.set_state("running");
    world.archive(&zip_of(&stub_exe(NEW)));
    world.env("STUB_NOOS_FAIL", format!("{OLD}:stop"));
    world.run(Shell::Desktop).assert_fails(&[
        say(&format!("downloading noos {LOCAL} for {TARGET}")),
        error("could not stop the running node. Nothing was installed."),
    ]);
    assert_eq!(
        fs::read(world.exe()).unwrap(),
        fs::read(stub_exe(OLD)).unwrap(),
        "noos.exe is the old one"
    );
    let names: Vec<_> = fs::read_dir(world.install_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["noos.exe"]);
    assert_eq!(world.state(), "running");
    assert_eq!(world.user_path.as_deref(), Some(USER_PATH));
}

/// Denies everyone writing into a folder, until dropped.
struct DenyWrites(PathBuf);

impl DenyWrites {
    fn to(dir: &Path) -> Self {
        let status = Command::new("icacls")
            .arg(dir)
            .args(["/deny", "*S-1-1-0:(W)"])
            .output()
            .expect("run icacls");
        assert!(status.status.success(), "deny writes to {}", dir.display());
        Self(dir.to_owned())
    }
}

impl Drop for DenyWrites {
    fn drop(&mut self) {
        let _ = Command::new("icacls")
            .arg(&self.0)
            .args(["/remove:d", "*S-1-1-0"])
            .output();
    }
}

// --- Criterion 9: what counts as a running node ------------------------------------------------------

#[test]
fn node_is_asked_about_and_restarted_at_the_install_path_in_this_environment() {
    let mut world = World::new();
    world.place_old(&stub_exe(OLD));
    world.set_state("running");
    world.archive(&zip_of(&stub_exe(NEW)));
    let run = world.run(Shell::Desktop);
    assert_eq!(run.code, Some(0), "{run:?}");

    let log = fs::read_to_string(world.stub_log()).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 4, "{log}");
    for line in &lines[1..] {
        assert_eq!(
            line.splitn(3, ' ').nth(2).unwrap(),
            format!("{} {}", world.exe().display(), world.home().display()),
            "run from the install path, with the installer's NOOS_HOME"
        );
    }
}

#[test]
fn node_running_from_another_path_is_left_alone() {
    let mut world = World::new();
    let id = start_node(&world, &real_exe());
    world.archive(&zip_of(&real_exe()));

    world
        .run(Shell::Desktop)
        .assert(0, &installed(LOCAL, REAL, &world.exe()));
    assert!(node_running(&world.config()), "the node still runs");
    assert_eq!(node_id(&world.config()), id);
}

#[test]
fn node_that_is_not_running_is_not_stopped() {
    let mut world = World::new();
    world.place_old(&stub_exe(OLD));
    world.set_state("not running");
    world.archive(&zip_of(&stub_exe(NEW)));
    world
        .run(Shell::Core)
        .assert(0, &installed(LOCAL, NEW, &world.exe()));
    assert_eq!(
        world.stub_runs(),
        [format!("{NEW} --version"), format!("{OLD} status")]
    );
}

// --- Criterion 10: noos.exe that can't be replaced ------------------------------------------------------

/// Holds noos.exe open, sharing only reading, so it can be run but not renamed or replaced.
fn hold_open(exe: &Path) -> fs::File {
    fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(exe)
        .expect("open noos.exe")
}

#[test]
fn failed_replace_restarts_the_node_on_the_old_noos() {
    for shell in SHELLS {
        let mut world = World::new();
        world.place_old(&real_exe());
        let id = start_node(&world, &world.exe());
        world.archive(&zip_of(&stub_exe(NEW)));

        let held = hold_open(&world.exe());
        world.run(shell).assert_fails(&[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            error(&format!(
                "could not install {}. The node was restarted on the old noos",
                world.exe().display()
            )),
        ]);
        drop(held);

        assert_eq!(
            fs::read(world.exe()).unwrap(),
            fs::read(real_exe()).unwrap()
        );
        assert_eq!(status(&world, &world.exe()), "running");
        assert_eq!(node_id(&world.config()), id);
        let names: Vec<_> = fs::read_dir(world.install_dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["noos.exe"], "nothing else is left");
        assert_eq!(world.user_path.as_deref(), Some(USER_PATH));
    }
}

#[test]
fn failed_replace_and_restart_says_how_to_start_it() {
    let mut world = World::new();
    world.place_old(&stub_exe(OLD));
    world.set_state("running");
    world.archive(&zip_of(&stub_exe(NEW)));
    world.env("STUB_NOOS_FAIL", format!("{OLD}:start"));

    let held = hold_open(&world.exe());
    world.run(Shell::Desktop).assert_fails(&[
        say(&format!("downloading noos {LOCAL} for {TARGET}")),
        error(&format!(
            "could not install {}, and the node did not start again. Start it with: noos start",
            world.exe().display()
        )),
    ]);
    drop(held);
    assert_eq!(
        fs::read(world.exe()).unwrap(),
        fs::read(stub_exe(OLD)).unwrap()
    );
    assert_eq!(world.state(), "not running");
    assert_eq!(world.user_path.as_deref(), Some(USER_PATH));
}

// --- Criterion 11: an upgrade restarts the running node ---------------------------------------------------

#[test]
fn upgrade_restarts_the_running_node_with_its_id() {
    for shell in SHELLS {
        let mut world = World::new();
        world.place_old(&real_exe());
        let id = start_node(&world, &world.exe());
        world.archive(&zip_of(&real_exe()));

        world.run(shell).assert(
            0,
            &[
                say(&format!("downloading noos {LOCAL} for {TARGET}")),
                say(&format!(
                    "installed noos {REAL} to {}",
                    world.exe().display()
                )),
                say(&format!("restarted the running node on noos {REAL}")),
                say(&format!(
                    "added {} to your PATH",
                    world.install_dir().display()
                )),
            ],
        );
        assert_eq!(version_of(&world.exe()), format!("noos {REAL}"));
        assert_eq!(status(&world, &world.exe()), "running");
        assert_eq!(node_id(&world.config()), id, "the node ID is unchanged");
    }
}

#[test]
fn upgrade_restarts_the_node_on_the_new_version() {
    let mut world = World::new();
    world.place_old(&stub_exe(OLD));
    world.set_state("running");
    world.archive(&zip_of(&stub_exe(NEW)));
    world.run(Shell::Desktop).assert(
        0,
        &[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            say(&format!(
                "installed noos {NEW} to {}",
                world.exe().display()
            )),
            say(&format!("restarted the running node on noos {NEW}")),
            say(&format!(
                "added {} to your PATH",
                world.install_dir().display()
            )),
        ],
    );
    assert_eq!(version_of(&world.exe()), format!("noos {NEW}"));
    assert_eq!(world.state(), "running");
}

// --- Criterion 12: the new noos doesn't start ---------------------------------------------------------------

#[test]
fn new_noos_that_does_not_start_fails_before_the_path() {
    for shell in SHELLS {
        let mut world = World::new();
        world.place_old(&stub_exe(OLD));
        world.set_state("running");
        world.archive(&zip_of(&stub_exe(NEW)));
        world.env("STUB_NOOS_FAIL", format!("{NEW}:start"));
        world.run(shell).assert_fails(&[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            say(&format!(
                "installed noos {NEW} to {}",
                world.exe().display()
            )),
            error(&format!(
                "installed noos {NEW}, but the node did not start again. Start it with: noos start"
            )),
        ]);
        assert_eq!(version_of(&world.exe()), format!("noos {NEW}"));
        assert_eq!(
            world.user_path.as_deref(),
            Some(USER_PATH),
            "the PATH is not updated"
        );
    }
}

// --- Criterion 13: the PATH can't be updated -----------------------------------------------------------------

#[test]
fn path_that_cannot_be_updated_fails() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        world.path_fails = true;
        world.run(shell).assert_fails(&[
            say(&format!("downloading noos {LOCAL} for {TARGET}")),
            say(&format!(
                "installed noos {NEW} to {}",
                world.exe().display()
            )),
            error(&format!(
                "installed noos {NEW}, but could not add {} to your PATH",
                world.install_dir().display()
            )),
        ]);
        assert_eq!(world.user_path.as_deref(), Some(USER_PATH));
    }
}

// --- Criterion 14: no node running, none started ----------------------------------------------------------------

#[test]
fn install_with_no_node_running_starts_none() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&real_exe()));
        world
            .run(shell)
            .assert(0, &installed(LOCAL, REAL, &world.exe()));
        assert_eq!(status(&world, &world.exe()), "not running");
        assert!(!node_running(&world.config()));
    }
}

// --- Criterion 15: a folder already in the PATH --------------------------------------------------------------------

fn assert_path_untouched(set: impl Fn(&mut World)) {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        set(&mut world);
        let (user, kind) = (world.user_path.clone(), world.user_kind.clone());
        world.run(shell).assert(
            0,
            &[
                say(&format!("downloading noos {LOCAL} for {TARGET}")),
                say(&format!(
                    "installed noos {NEW} to {}",
                    world.exe().display()
                )),
            ],
        );
        assert_eq!(world.user_path, user, "the user's PATH is unchanged");
        assert_eq!(world.user_kind, kind);
    }
}

#[test]
fn folder_in_the_users_path_changes_nothing() {
    assert_path_untouched(|world| {
        let dir = world.install_dir().display().to_string();
        world.user_path = Some(format!(r"C:\tools;{}", dir.to_uppercase()));
    });
}

#[test]
fn folder_in_the_machines_path_changes_nothing() {
    assert_path_untouched(|world| {
        let dir = world.install_dir().display().to_string();
        world.machine_path = Some(format!(r"{MACHINE_PATH};{}", dir.to_lowercase()));
    });
}

#[test]
fn path_entries_are_compared_expanded_and_written_like_the_folder() {
    // Equal once its variable is expanded, ignoring case.
    assert_path_untouched(|world| {
        let root = world.root().display().to_string();
        world.env("NOOS_TEST_ROOT", root.to_lowercase());
        world.user_path = Some(r"C:\tools;%NOOS_TEST_ROOT%\install\NOOS".to_owned());
    });
    // Entries written otherwise, with `.` or `..` parts, a trailing backslash, quotes, spaces,
    // forward slashes, or relative, are not the folder, which is added after them.
    for entry in [
        r"%NOOS_TEST_ROOT%\install\.\bin\..\noos",
        r"%NOOS_TEST_ROOT%\install\noos\",
        r#""%NOOS_TEST_ROOT%\install\noos""#,
        r" %NOOS_TEST_ROOT%\install\noos",
        r"%NOOS_TEST_ROOT%/install/noos",
        r"install\noos",
    ] {
        for shell in SHELLS {
            let mut world = World::new();
            world.archive(&zip_of(&stub_exe(NEW)));
            let root = world.root().display().to_string();
            world.env("NOOS_TEST_ROOT", root);
            world.user_path = Some(entry.to_owned());
            let lines = installed(LOCAL, NEW, &world.exe());
            world.run(shell).assert(0, &lines);
            assert_eq!(
                world.user_path,
                Some(format!("{entry};{}", world.install_dir().display())),
                "{entry} is not the folder"
            );
        }
    }
}

// --- Criterion 16: adding the folder to the user's PATH ------------------------------------------------------------

fn assert_path_becomes(before: Option<&str>, after: impl Fn(&str) -> String) {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        world.user_path = before.map(str::to_owned);
        let lines = installed(LOCAL, NEW, &world.exe());
        world.run(shell).assert(0, &lines);
        let folder = world.install_dir().display().to_string();
        assert_eq!(world.user_path.as_deref(), Some(after(&folder).as_str()));
        assert_eq!(
            world.user_kind.as_deref(),
            Some("ExpandString"),
            "the PATH stays an expandable string"
        );
    }
}

#[test]
fn unset_path_becomes_the_folder() {
    assert_path_becomes(None, str::to_owned);
}

#[test]
fn empty_path_becomes_the_folder() {
    assert_path_becomes(Some(""), str::to_owned);
}

#[test]
fn path_ending_in_a_semicolon_gets_the_folder() {
    assert_path_becomes(Some(r"%USERPROFILE%\bin;C:\tools;"), |folder| {
        format!(r"%USERPROFILE%\bin;C:\tools;{folder}")
    });
}

#[test]
fn path_gets_a_semicolon_and_the_folder() {
    assert_path_becomes(Some(r"%USERPROFILE%\bin;C:\tools"), |folder| {
        format!(r"%USERPROFILE%\bin;C:\tools;{folder}")
    });
}

#[test]
fn noos_runs_in_the_same_window_after_install() {
    for shell in SHELLS {
        let mut world = World::new();
        world.archive(&zip_of(&stub_exe(NEW)));
        world.before =
            "$NoosTestBefore = [bool] (Get-Command noos -ErrorAction SilentlyContinue)\n"
                .to_owned();
        world.after =
            "[Console]::Out.Write(\"before: $NoosTestBefore, after: $(noos --version)\")\n"
                .to_owned();
        let run = world.run(shell);
        assert_eq!(
            run.stderr,
            installed(LOCAL, NEW, &world.exe()).join("\n") + "\n"
        );
        assert_eq!(run.stdout, format!("before: False, after: noos {NEW}"));
        assert_eq!(run.code, Some(0));
    }
}

// --- Criterion 17: NOOS_VERSION ---------------------------------------------------------------------------------------

#[test]
fn noos_version_installs_that_release() {
    for shell in SHELLS {
        let mut world = World::new();
        world.release_of("v9.8.7", false, &zip_of(&stub_exe(NEW)));
        world.release_of("v1.0.0", true, &zip_of(&stub_exe(OLD)));
        world.env("NOOS_VERSION", "v9.8.7");
        world
            .run(shell)
            .assert(0, &installed("v9.8.7", NEW, &world.exe()));
        assert_eq!(version_of(&world.exe()), format!("noos {NEW}"));
        assert_eq!(
            world.web_calls()[0],
            format!("Invoke-RestMethod {API}/tags/v9.8.7 Accept,X-GitHub-Api-Version")
        );
    }
}

// --- Criterion 18: a dry run ---------------------------------------------------------------------------------------------

#[test]
fn dry_run_prints_the_plan_and_changes_nothing() {
    for shell in SHELLS {
        let mut world = World::new();
        world.place_old(&stub_exe(OLD));
        world.set_state("running");
        world.release_of("v9.8.7", true, &zip_of(&stub_exe(NEW)));
        world.env("NOOS_DRY_RUN", "1");
        world.run(shell).assert(
            0,
            &[
                say("dry run: nothing is downloaded or changed"),
                say(&format!("  target: {TARGET}")),
                say("  version: v9.8.7"),
                say(&format!("  download: {DOWNLOADS}/v9.8.7/{ZIP}")),
                say(&format!("  install: {}", world.exe().display())),
            ],
        );
        assert_eq!(
            world.web_calls(),
            [format!(
                "Invoke-RestMethod {API}/latest Accept,X-GitHub-Api-Version"
            )]
        );
        assert_old_node_untouched(&world);
        assert!(world.stub_runs().is_empty(), "no noos was run");
    }
}

// --- The tests' own programs ---------------------------------------------------------------------

/// The `.exe` files in `dir` and its subfolders.
fn exes_in(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).expect("read a folder") {
        let path = entry.expect("a folder entry").path();
        if path.is_dir() {
            found.extend(exes_in(&path));
        } else if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        {
            found.push(path);
        }
    }
    found
}

/// The hashes of the programs cargo built for the workspace: the `.exe` files in the folder it
/// built noos.exe into.
fn cargo_built() -> Vec<String> {
    exes_in(real_exe().parent().expect("cargo's output folder"))
        .iter()
        .map(|exe| sha256_hex(&fs::read(exe).expect("read a cargo-built program")))
        .collect()
}

/// Antivirus may remove a new program that isn't signed, so the cases run and write no
/// program but those cargo built, and copies of them: no stub is compiled while they run.
#[test]
fn cases_write_no_programs_but_copies_of_cargo_built_ones() {
    let built = cargo_built();
    let is_built =
        |exe: &Path| built.contains(&sha256_hex(&fs::read(exe).expect("read a program")));
    for version in [OLD, NEW] {
        let stub = stub_exe(version);
        assert!(
            is_built(&stub),
            "stub {version} is cargo-built: {}",
            stub.display()
        );
    }

    // An upgrade over a running old stub, which makes the fixtures the cases share: zips of
    // both noos.exe cargo built and a stub.
    let mut world = World::new();
    world.place_old(&stub_exe(OLD));
    world.set_state("running");
    zip_of(&real_exe());
    world.archive(&zip_of(&stub_exe(NEW)));
    let run = world.run(Shell::Desktop);
    assert_eq!(run.code, Some(0), "the upgrade succeeds: {run:?}");
    assert_eq!(version_of(&world.exe()), format!("noos {NEW}"));

    // The programs in the fixtures, in their zips, and in the case's folder.
    let unzipped = tempfile::tempdir().expect("a temp folder");
    for (index, zip) in fs::read_dir(fixtures())
        .expect("read the fixtures")
        .map(|entry| entry.expect("a fixture").path().join(ZIP))
        .filter(|zip| zip.is_file())
        .enumerate()
    {
        let into = unzipped.path().join(index.to_string());
        fs::create_dir_all(&into).expect("create a folder to unzip into");
        let status = Command::new("tar")
            .arg("-xf")
            .arg(&zip)
            .arg("-C")
            .arg(&into)
            .status()
            .expect("run tar");
        assert!(status.success(), "tar unzipped {}", zip.display());
    }
    let written: Vec<_> = [fixtures().as_path(), unzipped.path(), world.root()]
        .into_iter()
        .flat_map(exes_in)
        .collect();
    assert!(
        written.len() >= 3,
        "found the zipped and installed programs: {written:?}"
    );
    for exe in &written {
        assert!(
            is_built(exe),
            "{} is a copy of a cargo-built program",
            exe.display()
        );
    }
}
