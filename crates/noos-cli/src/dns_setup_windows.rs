use std::{
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use noos_node::DnsAddress;

pub const RULE_NAME: &str = "noos";

const NAMESPACE: &str = ".noos";

const RULE_COMMENT: &str = "Sends the lookups of .noos names to the noos node; noos dns remove \
                            takes it away";

const DNS_PORT: u16 = 53;

const ELEVATED_LEVELS: [&str; 2] = ["\"S-1-16-12288\"", "\"S-1-16-16384\""];

const ADMINISTRATORS: &str = "\"S-1-5-32-544\"";

pub fn needs_rights(action: &str) -> io::Error {
    io::Error::other(format!("noos dns {action} needs administrator rights"))
}

pub const UNELEVATED_FAILED: &str = "couldn't start the node without administrator rights";

const ADMINISTRATOR_PRIVILEGES: [&str; 4] = [
    "\"SeTakeOwnershipPrivilege\"",
    "\"SeBackupPrivilege\"",
    "\"SeRestorePrivilege\"",
    "\"SeLoadDriverPrivilege\"",
];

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

pub const ADMINISTRATOR_NODE: &str = "the running node has administrator rights; stop it with \
                                      `noos stop` and start it from a shell that isn't elevated";

const ADMINISTRATOR_MARK: &str = "node-administrator";

pub fn clear_administrator_mark(config: &noos_node::Config) {
    let _ = std::fs::remove_file(config.data_dir.join(ADMINISTRATOR_MARK));
}

pub fn marked_administrator(config: &noos_node::Config) -> bool {
    config.data_dir.join(ADMINISTRATOR_MARK).exists()
}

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

pub fn is_set_up() -> io::Result<bool> {
    let count = powershell(&format!("@({OURS}).Count"))?;
    Ok(count.trim() != "0" || marked_set_up())
}

fn setup_mark() -> PathBuf {
    let root = std::env::var_os("ProgramData")
        .filter(|root| !root.is_empty())
        .unwrap_or_else(|| OsString::from(r"C:\ProgramData"));
    Path::new(&root).join("noos-dns-setup")
}

fn marked_set_up() -> bool {
    setup_mark().exists()
}

const OURS: &str = "Get-DnsClientNrptRule | Where-Object { $_.DisplayName -eq 'noos' -and \
                    @($_.Namespace) -contains '.noos' }";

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

pub fn start_as_user(exe: &Path, data_dir: &Path, vars: &[(OsString, OsString)]) -> io::Result<()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let env_file = data_dir.join(format!("start-as-user-{}-{nanos}.env", std::process::id()));
    {
        use std::io::Write;
        let mut file = noos_sys::windows::create_new(&env_file)?;
        file.write_all(environment_text(vars).as_bytes())?;
    }
    let _started = Started {
        env_file: env_file.clone(),
    };

    noos_sys::windows::detach_std_handles();
    let mut start =
        noos_sys::basic_user::spawn(exe, &["--start-as-user".as_ref(), env_file.as_os_str()])
            .map_err(|err| io::Error::other(format!("{UNELEVATED_FAILED}: {err}")))?;
    start.wait()?;
    Ok(())
}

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

pub struct Started {
    env_file: PathBuf,
}

impl Drop for Started {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.env_file);
    }
}

fn powershell(script: &str) -> io::Result<String> {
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

fn encoded(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64(&bytes)
}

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

fn powershell_exe() -> PathBuf {
    system32(r"WindowsPowerShell\v1.0\powershell.exe")
}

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
