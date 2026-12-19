//! What `noos dns setup` and `noos dns remove` change on Windows, and how.
//!
//! # The problem
//!
//! `noos dns` serves the network's services on `127.77.0.x` addresses, which Windows has on its
//! loopback already, at the ports they were exposed at, and the node answers DNS queries for their
//! names. But Windows asks its own DNS servers about every name, and sends a lookup to port 53
//! only, so `basalt.reno.noos` resolves nowhere until Windows is told to ask the node.
//!
//! # What the commands do
//!
//! `noos dns setup`, run from an elevated shell, adds one rule to the Name Resolution Policy
//! Table (NRPT), the table of rules Windows' DNS client follows before anything else: every
//! lookup of a name ending in `.noos` goes to `127.0.0.1`, at port 53. Windows keeps the rule, in
//! its registry, across restarts, whether the node runs or not, and `Get-DnsClientNrptRule` shows
//! it. Then it turns `noos dns` on. `noos dns remove` takes the rule away again and turns `noos
//! dns` off. Nothing is redirected: a service is reached at the port it was exposed at, on its
//! own address, as `noos dns` lists it.
//!
//! The rule is the one with the display name [`RULE_NAME`] and the namespace `.noos`; every other
//! rule stays as it is. The work runs in Windows PowerShell, whose cmdlets are the documented way
//! to change the NRPT, with what they print left out.
//!
//! Both commands check first that the shell is elevated, from the groups `whoami /groups` shows:
//! the Administrators group, and a high, or system, integrity level. Without them they fail with
//! `noos dns <action> needs administrator rights`, before anything else.
//!
//! # The node runs as the user
//!
//! A process started from an elevated shell is elevated too, and so would be a node that a
//! command run there starts in the background: `noos start`, `noos dns setup`, or any command
//! that starts the node. So from an elevated shell every command starts it through `runas
//! /trustlevel:0x20000`, Windows' own way of running a program with the rights of a basic user:
//! the same user, with the Administrators group used for deny only and the privileges of an
//! administrator taken away. `runas` starts the program with that user's environment, not this
//! one's, and takes only a command line, so the program it runs is `noos --start-as-user <FILE>`,
//! which no help shows, which starts the node as `noos start` does, with this command's
//! environment, read from a file private to the user that it deletes.
//!
//! `noos start --foreground` runs the node in its own process, so from an elevated shell it stays
//! elevated: taking a running process's rights away needs a Windows call that nothing in std,
//! tokio or the dependencies wraps safely. So while the device is set up, which a file of
//! setup's says ([`marked_set_up`]), it refuses from an elevated shell, with [`START_ELEVATED`];
//! otherwise it runs as it always has. A node run so before setup says so in its data directory
//! as it starts ([`mark_administrator`]), and `noos dns setup` and `noos dns remove` don't reuse
//! it: they fail with [`ADMINISTRATOR_NODE`], changing nothing. `noos dns remove` with nothing to
//! undo succeeds, changing nothing, all the same.

use std::{
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use noos_node::DnsAddress;

/// The display name of the NRPT rule `noos dns setup` adds, which is how it finds the rule again.
pub const RULE_NAME: &str = "noos";

/// The namespace of the rule: every name ending in `.noos`.
const NAMESPACE: &str = ".noos";

/// What the rule says about itself, as `Get-DnsClientNrptRule` shows it.
const RULE_COMMENT: &str = "Sends the lookups of .noos names to the noos node; noos dns remove \
                            takes it away";

/// The only port Windows sends lookups to.
const DNS_PORT: u16 = 53;

/// The integrity levels of an elevated process, as `whoami /groups` shows their SIDs: high, and
/// system.
const ELEVATED_LEVELS: [&str; 2] = ["\"S-1-16-12288\"", "\"S-1-16-16384\""];

/// The Administrators group's SID, as `whoami /groups` shows it.
const ADMINISTRATORS: &str = "\"S-1-5-32-544\"";

/// The SAFER level `runas` gives the node: a basic user, with no administrator's rights.
const BASIC_USER: &str = "/trustlevel:0x20000";

/// The error of `noos dns <action>` run from a shell that isn't elevated.
pub fn needs_rights(action: &str) -> io::Error {
    io::Error::other(format!("noos dns {action} needs administrator rights"))
}

/// Privileges that only an administrator's token holds, as `whoami /priv` names them, which no
/// language changes. A basic user's token, as `runas /trustlevel:0x20000` makes it, has none of
/// them, even where it keeps a high integrity level and lists the Administrators group, used for
/// deny only: on a Windows with User Account Control off, as GitHub's runners are.
const ADMINISTRATOR_PRIVILEGES: [&str; 4] = [
    "\"SeTakeOwnershipPrivilege\"",
    "\"SeBackupPrivilege\"",
    "\"SeRestorePrivilege\"",
    "\"SeLoadDriverPrivilege\"",
];

/// Whether this process runs as an administrator, elevated: `whoami /groups` shows the
/// Administrators group and a high, or system, integrity level, and `whoami /priv` an
/// administrator's privilege ([`ADMINISTRATOR_PRIVILEGES`]). A `whoami` that can't say is taken
/// as no.
pub fn elevated() -> bool {
    let whoami = |what: &str| {
        Command::new(system32("whoami.exe"))
            .args([what, "/fo", "csv", "/nh"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let Some(groups) = whoami("/groups") else {
        return false;
    };
    if !groups.contains(ADMINISTRATORS)
        || !ELEVATED_LEVELS.iter().any(|level| groups.contains(level))
    {
        return false;
    }
    whoami("/priv").is_some_and(|privileges| {
        ADMINISTRATOR_PRIVILEGES
            .iter()
            .any(|privilege| privileges.contains(privilege))
    })
}

/// What `noos dns setup` and `noos dns remove` say, changing nothing, when the node running runs
/// as an administrator.
pub const ADMINISTRATOR_NODE: &str = "the running node has administrator rights; stop it with \
                                      `noos stop` and start it from a shell that isn't elevated";

/// The file in a node's data directory that says the node running there runs as an
/// administrator: see [`mark_administrator`].
const ADMINISTRATOR_MARK: &str = "node-administrator";

/// Say in `config`'s data directory whether the node starting there runs as an administrator,
/// for [`marked_administrator`] to read: the file [`ADMINISTRATOR_MARK`] when it does, and none
/// when it doesn't. Only the node that holds the directory calls it, as it starts, so the file
/// is always the running node's; one a node killed left is gone once the next one starts. A file
/// that can't be written or removed is left as it is.
pub fn mark_administrator(config: &noos_node::Config, administrator: bool) {
    let mark = config.data_dir.join(ADMINISTRATOR_MARK);
    if administrator {
        let _ = std::fs::write(&mark, "");
    } else {
        let _ = std::fs::remove_file(&mark);
    }
}

/// Whether the node running in `config`'s data directory said it runs as an administrator, as
/// [`mark_administrator`] says it.
pub fn marked_administrator(config: &noos_node::Config) -> bool {
    config.data_dir.join(ADMINISTRATOR_MARK).exists()
}

/// The name server the rule sends the lookups to, for a node that answers DNS queries on
/// `address`: its first numeric address, `127.0.0.1` for `127.0.0.1` and `localhost` and `::1`
/// for `[::1]`. A port other than 53 fails, since Windows sends lookups to port 53 only.
pub fn name_server(address: &DnsAddress) -> io::Result<String> {
    let at = address
        .socket_addrs()
        .into_iter()
        .next()
        .expect("a DnsAddress stands for an address");
    if at.port() != DNS_PORT {
        return Err(io::Error::other(
            "Windows sends lookups only to port 53; unset NOOS_DNS_ADDRESS or give it port 53",
        ));
    }
    Ok(at.ip().to_string())
}

/// Whether this device is set up: the NRPT has the rule [`setup`] adds, or the file that says
/// so is there ([`marked_set_up`]), which [`remove`] takes away with it.
pub fn is_set_up() -> io::Result<bool> {
    let count = powershell(&format!("@({OURS}).Count"))?;
    Ok(count.trim() != "0" || marked_set_up())
}

/// The file [`setup`] makes, and [`remove`] deletes, which says this device is set up:
/// `%ProgramData%\noos-dns-setup`, machine-wide as the NRPT rule is. Reading it takes no tool, so
/// `noos start --foreground` can ask on every start.
fn setup_mark() -> PathBuf {
    let root = std::env::var_os("ProgramData")
        .filter(|root| !root.is_empty())
        .unwrap_or_else(|| OsString::from(r"C:\ProgramData"));
    Path::new(&root).join("noos-dns-setup")
}

/// Whether this device is set up, as the file [`setup`] makes says: what `noos start
/// --foreground` asks before it would run a node as an administrator.
pub fn marked_set_up() -> bool {
    setup_mark().exists()
}

/// What `noos start --foreground` says from an elevated shell while the device is set up: the node
/// would run as an administrator.
pub const START_ELEVATED: &str = "this device is set up with noos dns setup, so the node can't \
                                  run as an administrator; start it from a shell that isn't \
                                  elevated";

/// The rules of the NRPT that `noos dns setup` added, in PowerShell.
const OURS: &str = "Get-DnsClientNrptRule | Where-Object { $_.DisplayName -eq 'noos' -and \
                    @($_.Namespace) -contains '.noos' }";

/// Add the rule sending every lookup of a name ending in `.noos` to `name_server`, unless it is
/// there already. A rule of ours that sends them elsewhere, from a setup for a node that answered
/// elsewhere, is replaced.
///
/// The file that says the device is set up ([`marked_set_up`]) is made first, and taken away
/// again if the rule can't be added.
pub fn setup(name_server: &str) -> io::Result<()> {
    let mark = setup_mark();
    let made = !mark.exists();
    std::fs::write(&mark, "")
        .map_err(|err| io::Error::other(format!("couldn't write {}: {err}", mark.display())))?;
    let name_server = quoted(name_server);
    let added = powershell(&format!(
        "$ours = @({OURS}); \
         if ($ours.Count -eq 1 -and (@($ours[0].Namespace) -join ',') -eq '{NAMESPACE}' -and \
             (@($ours[0].NameServers) -join ',') -eq {name_server}) {{ exit 0 }}; \
         $ours | ForEach-Object {{ Remove-DnsClientNrptRule -Name $_.Name -Force }}; \
         Add-DnsClientNrptRule -Namespace '{NAMESPACE}' -NameServers {name_server} \
             -DisplayName '{RULE_NAME}' -Comment {comment} | Out-Null; \
         Clear-DnsClientCache",
        comment = quoted(RULE_COMMENT),
    ));
    if let Err(err) = added {
        if made {
            let _ = std::fs::remove_file(&mark);
        }
        return Err(io::Error::other(format!(
            "couldn't add the NRPT rule for .noos names: {err}"
        )));
    }
    Ok(())
}

/// Take away the rule [`setup`] added, and clear the DNS client's cache of the names it answered;
/// then the file that says the device is set up.
pub fn remove() -> io::Result<()> {
    powershell(&format!(
        "@({OURS}) | ForEach-Object {{ Remove-DnsClientNrptRule -Name $_.Name -Force }}; \
         Clear-DnsClientCache"
    ))
    .map_err(|err| {
        io::Error::other(format!(
            "couldn't remove the NRPT rule for .noos names: {err}"
        ))
    })?;
    let mark = setup_mark();
    match std::fs::remove_file(&mark) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(io::Error::other(format!(
            "couldn't remove {}: {err}",
            mark.display()
        ))),
        _ => Ok(()),
    }
}

/// Run `exe --start-as-user`, which starts the node, as a basic user, through `runas`, with `vars`
/// as its whole environment, as the module says. `runas` returns once it has started it, so the
/// caller waits for the node.
///
/// `runas` gives the program it runs the user's own environment, and a command line too short
/// for a whole environment, so `vars` go through a file in `data_dir`, private to this user,
/// which `noos --start-as-user` reads and deletes ([`read_environment`]). The [`Started`] this
/// returns deletes it too, in case it never got to it.
pub fn start_as_user(
    exe: &Path,
    data_dir: &Path,
    vars: &[(OsString, OsString)],
) -> io::Result<Started> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let env_file = data_dir.join(format!("start-as-user-{}-{nanos}.env", std::process::id()));
    {
        use std::io::Write;
        let mut file = noos_sys::windows::create_new(&env_file)?;
        file.write_all(environment_text(vars).as_bytes())?;
    }
    let started = Started {
        env_file: env_file.clone(),
    };

    let line = format!(
        "\"{}\" --start-as-user \"{}\"",
        exe.display(),
        env_file.display()
    );
    let output = Command::new(system32("runas.exe"))
        .arg(BASIC_USER)
        .arg(line)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(started)
    } else {
        Err(io::Error::other(format!(
            "`runas {BASIC_USER}` couldn't start the node as this user{}",
            said(&output.stdout, &output.stderr)
        )))
    }
}

/// `vars` as the file [`start_as_user`] writes: each name and value followed by a NUL, which
/// neither can hold. A variable whose name has `=` in it, as Windows' `=C:` and the like that keep
/// each drive's folder, is left out: no program can set one.
fn environment_text(vars: &[(OsString, OsString)]) -> String {
    let mut text = String::new();
    for (key, value) in vars {
        let key = key.to_string_lossy();
        if key.is_empty() || key.contains('=') {
            continue;
        }
        text.push_str(&key);
        text.push('\0');
        text.push_str(&value.to_string_lossy());
        text.push('\0');
    }
    text
}

/// The environment in the file [`start_as_user`] wrote at `path`, which is deleted.
pub fn read_environment(path: &Path) -> io::Result<Vec<(OsString, OsString)>> {
    let text = std::fs::read_to_string(path);
    let _ = std::fs::remove_file(path);
    let text = text?;
    let mut parts = text.split('\0');
    let mut vars = Vec::new();
    while let (Some(key), Some(value)) = (parts.next(), parts.next()) {
        if !key.is_empty() {
            vars.push((OsString::from(key), OsString::from(value)));
        }
    }
    Ok(vars)
}

/// A `noos start` that [`start_as_user`] started: deletes the file of its environment when it
/// goes, if the script hasn't.
pub struct Started {
    env_file: PathBuf,
}

impl Drop for Started {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.env_file);
    }
}

/// Run `script` in Windows PowerShell, stopping at its first error, and return what it printed,
/// or fail with what it said.
fn powershell(script: &str) -> io::Result<String> {
    // An error is written as its message alone: what PowerShell writes on its own, with its
    // output redirected, is XML.
    let script = format!(
        "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; \
         try {{ {script} }} catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}"
    );
    let output = Command::new(powershell_exe())
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &encoded(&script),
        ])
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(io::Error::other(format!(
            "Windows PowerShell failed{}",
            said(&output.stderr, &output.stdout)
        )))
    }
}

/// What a tool said, on one line, after `: `, from the first of `first` and `then` that has
/// anything; or nothing.
fn said(first: &[u8], then: &[u8]) -> String {
    for text in [first, then] {
        let text = String::from_utf8_lossy(text);
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        if !lines.is_empty() {
            return format!(": {}", lines.join("; "));
        }
    }
    String::new()
}

/// `text` as a single-quoted PowerShell string, which expands nothing: each quote in it doubled,
/// the typographic ones too, which PowerShell takes as quotes as well.
fn quoted(text: &str) -> String {
    let mut quoted = String::from("'");
    for c in text.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

/// `script` as `-EncodedCommand` takes it: Base64 of its UTF-16LE, which no command line's quoting
/// can change.
fn encoded(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64(&bytes)
}

/// `bytes` in standard Base64, padded.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                text.push(char::from(ALPHABET[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

/// Windows PowerShell, which every Windows has, at its own path.
fn powershell_exe() -> PathBuf {
    system32(r"WindowsPowerShell\v1.0\powershell.exe")
}

/// A program in Windows' own `System32`, at its path, so nothing on `PATH` stands in for it.
fn system32(name: impl AsRef<OsStr>) -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .filter(|root| !root.is_empty())
        .unwrap_or_else(|| OsString::from(r"C:\Windows"));
    Path::new(&root).join("System32").join(name.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_is_standard_and_padded() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(encoded("ab"), "YQBiAA==");
    }

    #[test]
    fn a_quoted_string_doubles_its_quotes() {
        assert_eq!(quoted(r"C:\it's"), r"'C:\it''s'");
        assert_eq!(quoted("a\u{2019}b"), "'a\u{2019}\u{2019}b'");
        assert_eq!(quoted("$x `y"), "'$x `y'");
    }

    /// The file of the environment `noos --start-as-user` starts the node with gives back exactly
    /// the variables written to it, but those no program can set, and is deleted once read.
    #[test]
    fn the_environment_file_gives_back_its_variables_and_goes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vars.env");
        let vars: Vec<(OsString, OsString)> = [
            ("NOOS_HOME", r"C:\Users\it's me\noos"),
            ("=C:", r"C:\"),
            ("Path", r"C:\Windows;C:\Program Files (x86)\x"),
            ("NOOS_TEST_TEXT", "two\r\nlines = \u{e9}"),
            ("EMPTY", ""),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
        std::fs::write(&path, environment_text(&vars)).unwrap();

        let read = read_environment(&path).unwrap();

        let expected: Vec<_> = vars
            .iter()
            .filter(|(key, _)| key != "=C:")
            .cloned()
            .collect();
        assert_eq!(read, expected);
        assert!(!path.exists(), "the file is deleted");
    }

    #[test]
    fn only_port_53_has_a_name_server() {
        for (address, server) in [
            ("127.0.0.1:53", "127.0.0.1"),
            ("localhost:53", "127.0.0.1"),
            ("[::1]:53", "::1"),
        ] {
            let address: DnsAddress = address.parse().unwrap();
            assert_eq!(name_server(&address).unwrap(), server);
        }
        for address in ["127.0.0.1:5380", "localhost:54", "[::1]:5353"] {
            let address: DnsAddress = address.parse().unwrap();
            assert_eq!(
                name_server(&address).unwrap_err().to_string(),
                "Windows sends lookups only to port 53; unset NOOS_DNS_ADDRESS or give it port 53"
            );
        }
    }
}
